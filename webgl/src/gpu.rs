//! The graphics card, and the order in which commands reach it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::FxHashMap;
use wgpu::util::StagingBelt;

use crate::copies::Copier;
use crate::stats;

/// Size of the pieces of memory through which data goes to the graphics card.
const STAGING_CHUNK: u64 = 1 << 20;

/// Bytes of uploads that the graphics card may have waiting. The next ones have to wait then.
const MAX_FLYING: u64 = 64 << 20;

type Job = Box<dyn FnOnce() + Send>;

/// Threads that prepare pipelines while pages draw. Off unless `SANDERLING_WEBGL_FORESIGHT` is 1:
/// three of four guesses are wrong, and the driver keeps hundreds of megabytes for them. On
/// NVIDIA's driver, pages also had to wait longer than without them.
pub struct Helpers(Option<mpsc::Sender<Job>>);

impl Helpers {
    fn new() -> Self {
        if std::env::var_os("SANDERLING_WEBGL_FORESIGHT").is_some_and(|value| value == "1") {
            Self::start()
        } else {
            Self(None)
        }
    }

    pub fn start() -> Self {
        // Slow computers need the rest for the page.
        let count = std::thread::available_parallelism().map_or(1, |count| count.get() / 2);
        let (sender, jobs) = mpsc::channel::<Job>();
        let jobs = Arc::new(Mutex::new(jobs));
        let mut started = 0;
        for _ in 0..count.clamp(1, 3) {
            let jobs = jobs.clone();
            let work = move || {
                loop {
                    let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(job) = job else { return };
                    job();
                }
            };
            let thread = std::thread::Builder::new().name("WebGLShaders".into());
            match thread.spawn(work) {
                Ok(_) => started += 1,
                Err(error) => log::warn!("WebGL: no thread for shaders: {error}"),
            }
        }
        Self((started > 0).then_some(sender))
    }

    pub fn are_there(&self) -> bool {
        self.0.is_some()
    }

    /// Does it soon, or not at all.
    pub fn run(&self, job: impl FnOnce() + Send + 'static) {
        if let Some(sender) = &self.0 {
            // An error means that the threads have ended. Draws then do the work.
            let _ = sender.send(Box::new(job));
        }
    }
}

pub struct Gpu {
    pub helpers: Helpers,
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub features: wgpu::Features,
    pub limits: wgpu::Limits,
    /// How finished pictures reach the painter.
    pub exporter: sanderling_picture::Exporter,
    /// Lets the driver use its work again for pipelines that differ only a little.
    pub pipeline_cache: Option<wgpu::PipelineCache>,
    /// The largest gl_PointSize.
    pub max_point_size: f32,
    blendable: RefCell<FxHashMap<wgpu::TextureFormat, bool>>,
}

/// What makes drawing faster or closer to GL, if the graphics card has it.
const WANTED: wgpu::Features = wgpu::Features::FLOAT32_FILTERABLE
    .union(wgpu::Features::FLOAT32_BLENDABLE)
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::TEXTURE_COMPONENT_SWIZZLE)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ETC2)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
    .union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    .union(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
    .union(wgpu::Features::VERTEX_WRITABLE_STORAGE)
    .union(wgpu::Features::CLEAR_TEXTURE)
    .union(wgpu::Features::TIMESTAMP_QUERY)
    .union(wgpu::Features::PIPELINE_CACHE)
    .union(wgpu::Features::UNRESTRICTED_BYTES_PER_ROW);

/// Every backend has it. The pipelines of `copies` get their parameters this way.
const NEEDED: wgpu::Features = wgpu::Features::IMMEDIATES;

impl Gpu {
    pub fn new() -> Result<Rc<Self>, String> {
        Self::with_features(WANTED)
    }

    /// Uses only those of these features that the graphics card has.
    pub fn with_features(wanted: wgpu::Features) -> Result<Rc<Self>, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = sanderling_picture::BACKEND;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|error| error.to_string())?;
        let features = adapter.features() & (wanted | NEEDED);
        let limits = adapter.limits();
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("WebGL"),
            required_features: features,
            required_limits: limits.clone(),
            // Otherwise wgpu asks for 256 MB at a time.
            memory_hints: wgpu::MemoryHints::Manual {
                suballocated_device_memory_block_size: 8 << 20..128 << 20,
            },
            ..Default::default()
        };
        let (device, queue, max_point_size) = match with_large_points(&adapter, &descriptor) {
            Some(opened) => opened,
            None => {
                let (device, queue) = pollster::block_on(adapter.request_device(&descriptor))
                    .map_err(|error| error.to_string())?;
                (device, queue, POINT_SIZE)
            }
        };
        // Pages can cause errors that we did not foresee. They must not end the browser.
        device.on_uncaptured_error(Arc::new(|error| log::error!("WebGL: {error}")));
        let exporter = sanderling_picture::Exporter::new(&device, &queue);
        let pipeline_cache = features.contains(wgpu::Features::PIPELINE_CACHE).then(|| {
            let data = kept::take();
            let descriptor = wgpu::PipelineCacheDescriptor {
                label: None,
                data: data.as_deref(),
                fallback: true,
            };
            // SAFETY: it comes from `get_data`, and is left out if another graphics card or driver
            // has made it.
            unsafe { device.create_pipeline_cache(&descriptor) }
        });
        if let Some(cache) = &pipeline_cache {
            kept::keep(cache.clone());
        }
        Ok(Rc::new(Self {
            pipeline_cache,
            helpers: Helpers::new(),
            exporter,
            max_point_size,
            blendable: RefCell::default(),
            instance,
            adapter,
            device,
            queue,
            features,
            limits,
        }))
    }

    /// Waits until everything that was sent is done. For another thread.
    pub fn finisher(&self) -> impl FnOnce() + Send + 'static {
        let device = self.device.clone();
        move || {
            if let Err(error) = device.poll(wgpu::PollType::wait_indefinitely()) {
                log::error!("Waiting for the graphics card failed: {error}");
            }
        }
    }

    pub fn can_blend(&self, format: wgpu::TextureFormat) -> bool {
        *self
            .blendable
            .borrow_mut()
            .entry(format)
            .or_insert_with(|| {
                let features = if self
                    .features
                    .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
                {
                    self.adapter.get_texture_format_features(format)
                } else {
                    format.guaranteed_format_features(self.features)
                };
                features
                    .flags
                    .contains(wgpu::TextureFormatFeatureFlags::BLENDABLE)
            })
    }
}

/// The largest point without [`with_large_points`]. Metal always has large ones, up to this size.
const POINT_SIZE: f32 = if cfg!(target_os = "macos") { 511. } else { 1. };

#[cfg(target_os = "macos")]
fn with_large_points(
    _: &wgpu::Adapter,
    _: &wgpu::DeviceDescriptor,
) -> Option<(wgpu::Device, wgpu::Queue, f32)> {
    None
}

/// Opens the graphics card with points of more than one pixel, which wgpu itself never asks for.
/// None if there are none, or if this does not work.
#[cfg(not(target_os = "macos"))]
fn with_large_points(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor,
) -> Option<(wgpu::Device, wgpu::Queue, f32)> {
    // The first family, as in wgpu.
    const FAMILY: u32 = 0;
    let features = descriptor.required_features;
    // SAFETY: the device comes from this adapter and has everything that wgpu asks for, and
    // wgpu alone owns it from then on.
    unsafe {
        let (opened, largest) = {
            let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
            let instance = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            if instance.get_physical_device_features(physical).large_points == 0 {
                return None;
            }
            let limits = instance.get_physical_device_properties(physical).limits;
            let extensions = hal.required_device_extensions(features);
            let names: Vec<_> = extensions.iter().map(|name| name.as_ptr()).collect();
            let queues = [ash::vk::DeviceQueueCreateInfo::default()
                .queue_family_index(FAMILY)
                .queue_priorities(&[1.])];
            let mut wanted = hal.physical_device_features(&extensions, features);
            let info = wanted.add_to_device_create(
                ash::vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&names),
            );
            let mut plain = info.p_enabled_features.as_ref().copied()?;
            plain.large_points = 1;
            let info = info.enabled_features(&plain);
            let device = instance
                .create_device(physical, &info, None)
                .inspect_err(|error| log::warn!("WebGL: no large points: {error}"))
                .ok()?;
            let opened = hal
                .device_from_raw(
                    device,
                    None,
                    &extensions,
                    features,
                    &descriptor.required_limits,
                    &descriptor.memory_hints,
                    FAMILY,
                    0,
                )
                .inspect_err(|error| log::warn!("WebGL: no large points: {error}"))
                .ok()?;
            (opened, limits.point_size_range[1])
        };
        let (device, queue) = adapter
            .create_device_from_hal(opened, descriptor)
            .inspect_err(|error| log::warn!("WebGL: no large points: {error}"))
            .ok()?;
        Some((device, queue, largest))
    }
}

/// When something was last used by the commands that are being collected.
#[derive(Debug, Default)]
pub struct Use {
    /// The batch in which `main` last read or wrote it.
    main: Cell<u64>,
}

/// Collects commands. There are two lists, which run one after the other: `early` and `main`.
/// Uploads go to `early` if nothing in `main` has used their target yet, so that they do not
/// interrupt a render pass.
pub struct Recorder {
    gpu: Rc<Gpu>,
    batch: u64,
    early: Option<wgpu::CommandEncoder>,
    main: Option<wgpu::CommandEncoder>,
    /// Goes to `main`. Has to end before anything else does.
    pub pass: Option<wgpu::RenderPass<'static>>,
    pub copier: Rc<Copier>,
    belt: RefCell<StagingBelt>,
    staged: u64,
    replaced_buffers: u64,
    /// The most bytes of uploads that were on their way at once since `belt` was made, and since
    /// it was last trimmed.
    most_flying: u64,
    lately_flying: u64,
    /// Bytes of textures that were replaced, but that bind groups may still hold.
    pub replaced: Cell<u64>,
    /// Sent uploads that the graphics card may not have read yet, oldest first: when they were
    /// sent, and how many bytes.
    flying: VecDeque<(Option<wgpu::SubmissionIndex>, u64, Arc<AtomicBool>)>,
    pub ring: Ring,
    /// Whether an occlusion query runs in the open pass.
    pub counting: bool,
}

/// Buffers for small data of single draws, such as uniforms. They are filled in main memory and
/// sent all at once before the commands that read them.
#[derive(Default)]
pub struct Ring {
    chunks: Vec<RingChunk>,
    current: usize,
}

struct RingChunk {
    buffer: wgpu::Buffer,
    data: Vec<u8>,
}

/// More than a uniform buffer may have.
const RING_CHUNK: usize = 1 << 20;

impl Ring {
    /// Returns the number of the buffer and the place in it. `alignment` must be a power of two.
    fn push(&mut self, device: &wgpu::Device, data: &[u8], alignment: usize) -> (usize, u32) {
        loop {
            let Some(chunk) = self.chunks.get_mut(self.current) else {
                self.chunks.push(RingChunk {
                    buffer: device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("ring"),
                        size: RING_CHUNK as u64,
                        usage: wgpu::BufferUsages::UNIFORM
                            | wgpu::BufferUsages::VERTEX
                            | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }),
                    data: Vec::new(),
                });
                continue;
            };
            let start = chunk.data.len().next_multiple_of(alignment);
            if start + data.len() <= RING_CHUNK || chunk.data.is_empty() {
                chunk.data.resize(start, 0);
                chunk
                    .data
                    .extend_from_slice(&data[..data.len().min(RING_CHUNK)]);
                return (self.current, start as u32);
            }
            self.current += 1;
        }
    }

    pub fn buffer(&self, chunk: usize) -> &wgpu::Buffer {
        &self.chunks[chunk].buffer
    }

    fn send(&mut self, queue: &wgpu::Queue) {
        for chunk in &mut self.chunks {
            if !chunk.data.is_empty() {
                chunk.data.resize(chunk.data.len().next_multiple_of(4), 0);
                queue.write_buffer(&chunk.buffer, 0, &chunk.data);
                chunk.data.clear();
            }
        }
        self.current = 0;
    }
}

impl Recorder {
    pub fn new(gpu: Rc<Gpu>) -> Self {
        let belt = StagingBelt::new(gpu.device.clone(), STAGING_CHUNK);
        Self {
            gpu,
            batch: 1,
            early: None,
            main: None,
            pass: None,
            copier: Rc::default(),
            belt: RefCell::new(belt),
            staged: 0,
            replaced_buffers: 0,
            most_flying: 0,
            lately_flying: 0,
            replaced: Cell::new(0),
            flying: VecDeque::new(),
            ring: Ring::default(),
            counting: false,
        }
    }

    /// Keeps data for the commands of this batch. See [`Ring`].
    pub fn push(&mut self, data: &[u8], alignment: usize) -> (usize, u32) {
        self.ring.push(&self.gpu.device, data, alignment)
    }

    pub fn gpu(&self) -> &Rc<Gpu> {
        &self.gpu
    }

    /// The number of the batch that is being collected.
    pub fn batch(&self) -> u64 {
        self.batch
    }

    /// Notes that commands in `main` use this.
    pub fn uses(&self, resource: &Use) {
        resource.main.set(self.batch);
    }

    pub fn used_in_main(&self, resource: &Use) -> bool {
        resource.main.get() == self.batch
    }

    /// Ends the open render pass, if there is one.
    pub fn end_pass(&mut self) {
        if let Some(mut pass) = self.pass.take()
            && std::mem::take(&mut self.counting)
        {
            pass.end_occlusion_query();
        }
    }

    /// Commands that run after everything so far. Ends the open render pass.
    pub fn main(&mut self) -> &mut wgpu::CommandEncoder {
        self.end_pass();
        self.main.get_or_insert_with(|| encoder(&self.gpu, "main"))
    }

    fn early(&mut self) -> &mut wgpu::CommandEncoder {
        self.early
            .get_or_insert_with(|| encoder(&self.gpu, "early"))
    }

    /// Commands that change `target` and read nothing that `main` has written.
    pub fn for_upload(&mut self, target: &Use) -> &mut wgpu::CommandEncoder {
        if self.used_in_main(target) {
            self.main()
        } else {
            self.early()
        }
    }

    /// Writes into a buffer, after all commands so far that use it. Offset and length must be
    /// multiples of 4.
    pub fn write_buffer(&mut self, buffer: &wgpu::Buffer, in_use: &Use, offset: u64, data: &[u8]) {
        let Some(size) = NonZeroU64::new(data.len() as u64) else {
            return;
        };
        self.staged += size.get();
        self.for_upload(in_use);
        let encoder = if self.used_in_main(in_use) {
            self.main.as_mut()
        } else {
            self.early.as_mut()
        };
        self.belt
            .borrow_mut()
            .write_buffer(encoder.unwrap(), buffer, offset, size)
            .copy_from_slice(data);
    }

    /// Notes that a buffer was given up which this batch may still use. Counts like an upload, so
    /// that a page cannot pile them up before anything is sent.
    pub fn replaces(&mut self, size: u64) {
        self.replaced_buffers += size;
    }

    /// Bytes that sending this batch gives back.
    pub fn waiting(&self) -> u64 {
        self.staged + self.replaced_buffers
    }

    /// Memory to copy from in this batch: a buffer and the place in it. Fill it with `fill`.
    pub fn stage(
        &mut self,
        size: u64,
        alignment: u64,
        fill: impl FnOnce(wgpu::BufferViewMut),
    ) -> (wgpu::Buffer, u64) {
        self.staged += size;
        let mut belt = self.belt.borrow_mut();
        let slice = belt.allocate(
            NonZeroU64::new(size.next_multiple_of(4)).expect("nothing to stage"),
            NonZeroU64::new(alignment.max(8)).unwrap(),
        );
        fill(
            slice
                .get_mapped_range_mut()
                .expect("staging memory is mapped"),
        );
        (slice.buffer().clone(), slice.offset())
    }

    /// Gives back staging memory if much less was needed lately than before. The belt's own way
    /// keeps all chunks of a burst that has ended.
    pub fn trim(&mut self) {
        let lately = std::mem::take(&mut self.lately_flying);
        if self.most_flying > 4 * lately.max(STAGING_CHUNK) {
            self.drop_staging();
        }
    }

    /// Gives back all staging memory. What is on its way to the graphics card stays until it is
    /// there.
    pub fn drop_staging(&mut self) {
        if self.staged == 0 {
            *self.belt.get_mut() = StagingBelt::new(self.gpu.device.clone(), STAGING_CHUNK);
            self.most_flying = 0;
        }
    }

    /// Bytes that wait in main memory for this batch to be sent.
    pub fn staged(&self) -> u64 {
        self.staged
    }

    /// Sends everything to the graphics card.
    pub fn submit(&mut self) -> Option<wgpu::SubmissionIndex> {
        self.end_pass();
        self.replaced_buffers = 0;
        let encoders: Vec<_> = [self.early.take(), self.main.take()]
            .into_iter()
            .flatten()
            .collect();
        if encoders.is_empty() {
            return None;
        }
        let belt = self.belt.get_mut();
        belt.finish_and_recall_on_submit(encoders.last().unwrap());
        self.ring.send(&self.gpu.queue);
        self.batch += 1;
        let staged = std::mem::take(&mut self.staged);
        let queue = &self.gpu.queue;
        let index = stats::SUBMITS
            .time(|| queue.submit(encoders.into_iter().map(wgpu::CommandEncoder::finish)));
        if staged > 0 {
            stats::UPLOADED.fetch_add(staged, Ordering::Relaxed);
            let done = Arc::new(AtomicBool::new(false));
            let tell = done.clone();
            queue.on_submitted_work_done(move || tell.store(true, Ordering::Release));
            self.flying.push_back((index.clone(), staged, done));
            self.limit_flying();
        }
        index
    }

    /// Waits for the graphics card if too much staging memory is on its way to it.
    fn limit_flying(&mut self) {
        self.flying
            .retain(|(_, _, done)| !done.load(Ordering::Acquire));
        let mut bytes: u64 = self.flying.iter().map(|(_, bytes, _)| bytes).sum();
        self.most_flying = self.most_flying.max(bytes);
        self.lately_flying = self.lately_flying.max(bytes);
        while bytes > MAX_FLYING {
            let Some((submission_index, size, _)) = self.flying.pop_front() else {
                return;
            };
            bytes -= size;
            let wait = wgpu::PollType::Wait {
                submission_index,
                timeout: None,
            };
            let waited = stats::UPLOAD_STOPS.time(|| self.gpu.device.poll(wait));
            if let Err(error) = waited {
                log::error!("Waiting for uploads failed: {error}");
            }
        }
    }

    /// Sends everything and waits until the graphics card is done.
    pub fn finish(&mut self) {
        self.submit();
        if let Err(error) = self.gpu.device.poll(wgpu::PollType::wait_indefinitely()) {
            log::error!("Waiting for the graphics card failed: {error}");
        }
    }
}

fn encoder(gpu: &Gpu, label: &str) -> wgpu::CommandEncoder {
    gpu.device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) })
}

/// What the driver has made of the shaders of pages, for the next start. Drivers keep it in files of
/// their own, but not where they cannot write any.
pub mod kept {
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    /// Pages make many pipelines one after another. It takes a while to get all of them.
    const PAUSE: Duration = Duration::from_secs(1);
    const LONGEST_PAUSE: Duration = Duration::from_secs(20);

    static BEFORE: Mutex<Option<Vec<u8>>> = Mutex::new(None);
    static CACHE: Mutex<Option<wgpu::PipelineCache>> = Mutex::new(None);
    static MADE: OnceLock<mpsc::Sender<()>> = OnceLock::new();

    fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
        value.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For the next [`super::Gpu`]. `keep` hears what there is after new pipelines were made. Until
    /// this is called, nothing is kept.
    pub fn start(before: Option<Vec<u8>>, keep: impl Fn(&[u8]) + Send + 'static) {
        let mut last = before.clone().unwrap_or_default();
        *lock(&BEFORE) = before;
        let (sender, made) = mpsc::channel();
        if MADE.set(sender).is_err() {
            return;
        }
        let follow = move || {
            while made.recv().is_ok() {
                let start = Instant::now();
                while start.elapsed() < LONGEST_PAUSE && made.recv_timeout(PAUSE).is_ok() {}
                let cache = lock(&CACHE).clone();
                let Some(data) = cache.and_then(|cache| cache.get_data()) else {
                    continue;
                };
                if data != last {
                    keep(&data);
                    last = data;
                }
            }
        };
        if let Err(error) = thread::Builder::new()
            .name("KeptShaders".to_owned())
            .spawn(follow)
        {
            log::warn!("WebGL: shaders are not kept: {error}");
        }
    }

    pub(super) fn take() -> Option<Vec<u8>> {
        lock(&BEFORE).take()
    }

    pub(super) fn keep(cache: wgpu::PipelineCache) {
        if MADE.get().is_some() {
            *lock(&CACHE) = Some(cache);
        }
    }

    /// There is a new pipeline.
    pub(crate) fn made() {
        if let Some(made) = MADE.get() {
            let _ = made.send(());
        }
    }
}
