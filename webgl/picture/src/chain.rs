//! The pictures of one canvas, and who may use which of them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use parking_lot::Mutex;

use crate::system::{self, Export, Identity};

/// The painter keeps at most two (the one it shows, and the one before for as long as the
/// graphics card still reads it), and the graphics card may still work on another one. So there is
/// always one left to draw into. The fourth is only made if it is needed.
const PICTURES: usize = 4;

/// More than it can take to hear that a buffer is mapped, once the graphics card is done.
const MAPPING_TIME: Duration = Duration::from_secs(2);

pub const USAGES: wgpu::TextureUsages = wgpu::TextureUsages::COPY_SRC
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING)
    .union(wgpu::TextureUsages::RENDER_ATTACHMENT);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn new_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// The graphics card that pictures come from, and the way they leave it. Cheap to clone; all
/// clones share the way.
#[derive(Clone)]
pub struct Exporter(Arc<Source>);

struct Source {
    device: wgpu::Device,
    queue: wgpu::Queue,
    identity: Option<Identity>,
    copy: AtomicBool,
}

impl Exporter {
    /// Setting the environment variable `SANDERLING_WEBGL_COPY` to 1 turns sharing off.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let identity = system::identity(device);
        if identity.is_none() {
            log::warn!(
                "The graphics driver cannot export pictures. They are copied through main memory."
            );
        }
        let forced = std::env::var_os("SANDERLING_WEBGL_COPY").is_some_and(|value| value == "1");
        Self(Arc::new(Source {
            device: device.clone(),
            queue: queue.clone(),
            copy: AtomicBool::new(forced || identity.is_none()),
            identity,
        }))
    }

    /// Whether pictures are copied through main memory instead of being shared.
    pub fn copies(&self) -> bool {
        self.0.copy.load(Ordering::Acquire)
    }

    /// Gives up on sharing, for good.
    pub fn use_copies(&self) {
        self.0.copy.store(true, Ordering::Release);
    }

    pub(crate) fn identity(&self) -> Option<Identity> {
        self.0.identity
    }

    fn create(&self, size: [u32; 2]) -> Option<Arc<Picture>> {
        let device = &self.0.device;
        let limit = device.limits().max_texture_dimension_2d;
        if size.iter().any(|&side| side == 0 || side > limit) {
            return None;
        }
        let descriptor = wgpu::TextureDescriptor {
            label: Some("picture"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: USAGES,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        if !self.copies() {
            match self.checked(|| system::create(device, &descriptor)) {
                Some(Ok((texture, export))) => {
                    return Some(Picture::new(size, texture, Some(export)));
                }
                None => return None,
                Some(Err(error)) if system::is_out_of_memory(&error) => return None,
                Some(Err(error)) => {
                    log::warn!(
                        "Exporting a picture failed ({error}). From now on they are copied."
                    );
                    self.use_copies();
                }
            }
        }
        let texture = self.checked(|| device.create_texture(&descriptor))?;
        Some(Picture::new(size, texture, None))
    }

    /// Runs something that creates resources. Without this, wgpu would end the program when
    /// there is no memory left.
    fn checked<T>(&self, create: impl FnOnce() -> T) -> Option<T> {
        let device = &self.0.device;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let created = create();
        let errors = [ready(validation.pop()), ready(memory.pop())];
        for error in errors.iter().flatten() {
            log::error!("Making a picture failed: {error}");
        }
        errors.iter().all(Option::is_none).then_some(created)
    }

    fn finish_with(
        &self,
        commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
        submitted: impl FnOnce(),
    ) -> bool {
        let submission = self.0.queue.submit(commands);
        submitted();
        self.wait(submission)
    }

    /// Waits until the graphics card has carried out everything up to this submission. Other
    /// threads can go on submitting meanwhile.
    fn wait(&self, submission_index: Option<wgpu::SubmissionIndex>) -> bool {
        let wait = wgpu::PollType::Wait {
            submission_index,
            timeout: None,
        };
        match self.0.device.poll(wait) {
            Ok(_) => true,
            Err(error) => {
                log::error!("Waiting for a picture failed: {error}");
                false
            }
        }
    }
}

/// The result of a future that does not have to wait, like those of error scopes outside the web.
fn ready<T>(future: impl Future<Output = Option<T>>) -> Option<T> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => None,
    }
}

pub struct Picture {
    pub id: u64,
    pub size: [u32; 2],
    texture: wgpu::Texture,
    /// None if it can only be copied.
    pub export: Option<Export>,
    copy: Mutex<Copy>,
}

/// The picture in main memory.
#[derive(Default)]
struct Copy {
    buffer: Option<wgpu::Buffer>,
    /// The buffer has the contents of the texture, and can be read.
    filled: bool,
}

impl Picture {
    fn new(size: [u32; 2], texture: wgpu::Texture, export: Option<Export>) -> Arc<Self> {
        Arc::new(Self {
            id: new_id(),
            size,
            texture,
            export,
            copy: Mutex::default(),
        })
    }

    /// Bytes from one row to the next in the copy.
    fn pitch(&self) -> u32 {
        (self.size[0] * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
    }

    /// The contents are about to change.
    fn forget_copy(&self) {
        let mut copy = self.copy.lock();
        if std::mem::take(&mut copy.filled)
            && let Some(buffer) = &copy.buffer
        {
            buffer.unmap();
        }
    }

    fn fill_copy(&self, exporter: &Exporter, copy: &mut Copy) -> bool {
        if copy.filled {
            return true;
        }
        let device = &exporter.0.device;
        let bytes = u64::from(self.pitch()) * u64::from(self.size[1]);
        if copy.buffer.is_none() {
            copy.buffer = exporter.checked(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("copy of a picture"),
                    size: bytes,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })
            });
        }
        let Some(buffer) = &copy.buffer else {
            return false;
        };
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch()),
                    rows_per_image: None,
                },
            },
            self.texture.size(),
        );
        let (done, mapped) = mpsc::sync_channel(1);
        let finished = exporter.finish_with([encoder.finish()], || {
            buffer.map_async(wgpu::MapMode::Read, .., move |result| {
                let _ = done.send(result.is_ok());
            });
        });
        // The answer can come a moment later, if another thread polls at the same time.
        if finished && mapped.recv_timeout(MAPPING_TIME) == Ok(true) {
            copy.filled = true;
        } else {
            // It may be half way to being readable. Start over with a new one next time.
            copy.buffer = None;
        }
        copy.filled
    }

    /// Lets `read` have the contents and the number of bytes from one row to the next.
    pub fn read(&self, exporter: &Exporter, read: impl FnOnce(&[u8], u32)) -> bool {
        let mut copy = self.copy.lock();
        if !self.fill_copy(exporter, &mut copy) {
            return false;
        }
        let Some(Ok(bytes)) = copy
            .buffer
            .as_ref()
            .map(|buffer| buffer.get_mapped_range(..))
        else {
            return false;
        };
        read(&bytes, self.pitch());
        true
    }
}

/// What the painter gets to see of a chain. Keeps the newest picture even after the chain is gone.
#[derive(Clone)]
pub struct Front(pub(crate) Arc<Shared>);

pub struct Shared {
    pub id: u64,
    pub exporter: Exporter,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    pictures: Vec<Slot>,
    /// The picture that was finished last.
    newest: Option<Finished>,
    /// Counts finished pictures.
    serial: u64,
}

struct Slot {
    picture: Arc<Picture>,
    /// The painter, or OpenGL on its behalf, reads it. Must not be drawn into.
    held: bool,
    /// The graphics card may still be drawing it.
    busy: bool,
}

#[derive(Clone)]
pub struct Finished {
    pub picture: Arc<Picture>,
    pub serial: u64,
}

impl State {
    fn is_newest(&self, picture: &Picture) -> bool {
        matches!(&self.newest, Some(newest) if newest.picture.id == picture.id)
    }

    fn set_busy(&mut self, picture: &Picture, busy: bool) {
        let mut slots = self.pictures.iter_mut();
        if let Some(slot) = slots.find(|slot| slot.picture.id == picture.id) {
            slot.busy = busy;
        }
    }

    /// Drops the pictures that nobody needs, apart from those for which `keep` is true.
    fn tidy(&mut self, keep: impl Fn(&Picture) -> bool) {
        let newest = self.newest.as_ref().map(|newest| newest.picture.id);
        self.pictures.retain(|slot| {
            slot.held || slot.busy || Some(slot.picture.id) == newest || keep(&slot.picture)
        });
    }
}

impl Shared {
    /// The newest picture unless it is the one that the painter already has. It is not drawn into
    /// until it is let go.
    pub fn hold_newest(&self, known_serial: u64) -> Option<Finished> {
        let mut state = self.state.lock();
        let newest = state.newest.clone()?;
        if newest.serial == known_serial {
            return None;
        }
        let mut slots = state.pictures.iter_mut();
        slots
            .find(|slot| slot.picture.id == newest.picture.id)?
            .held = true;
        Some(newest)
    }

    pub fn let_go(&self, picture: u64) {
        let mut state = self.state.lock();
        if let Some(slot) = state
            .pictures
            .iter_mut()
            .find(|slot| slot.picture.id == picture)
        {
            slot.held = false;
        }
    }

    /// Whether the picture is still part of the chain.
    pub fn has(&self, picture: u64) -> bool {
        let state = self.state.lock();
        state.pictures.iter().any(|slot| slot.picture.id == picture)
    }
}

/// The pictures of one canvas, for the thread that draws them.
pub struct Chain {
    shared: Arc<Shared>,
    drawing: Option<Arc<Picture>>,
}

impl Chain {
    pub fn new(exporter: &Exporter) -> Self {
        Self {
            shared: Arc::new(Shared {
                id: new_id(),
                exporter: exporter.clone(),
                state: Mutex::default(),
            }),
            drawing: None,
        }
    }

    /// Lets go of the pictures that are neither shown nor the newest.
    pub fn rest(&mut self) {
        self.drawing = None;
        self.shared.state.lock().tidy(|_| false);
    }

    pub fn front(&self) -> Front {
        Front(self.shared.clone())
    }

    /// The texture to copy or resolve the finished picture into, and to [`publish`](Self::publish)
    /// then. Its old contents are undefined, so all of it has to be written. Never waits. None if
    /// there is no memory for it, or if the size is impossible.
    pub fn next(&mut self, size: [u32; 2]) -> Option<wgpu::Texture> {
        let copies = self.shared.exporter.copies();
        let fits =
            |picture: &Picture| picture.size == size && !(copies && picture.export.is_some());
        if !self.drawing.as_deref().is_some_and(fits) {
            self.drawing = None;
            self.drawing = self.take(fits).or_else(|| {
                let picture = self.shared.exporter.create(size)?;
                let mut state = self.shared.state.lock();
                state.pictures.push(Slot {
                    picture: picture.clone(),
                    held: false,
                    busy: false,
                });
                Some(picture)
            });
        }
        let picture = self.drawing.as_ref()?;
        picture.forget_copy();
        Some(picture.texture.clone())
    }

    /// Finds a picture that can be drawn into, or makes room for a new one.
    fn take(&self, fits: impl Fn(&Picture) -> bool) -> Option<Arc<Picture>> {
        let mut state = self.shared.state.lock();
        state.tidy(&fits);
        let free = |state: &State, newest_too: bool| {
            let mut slots = state.pictures.iter();
            let slot = slots.find(|slot| {
                !slot.held
                    && !slot.busy
                    && fits(&slot.picture)
                    && (newest_too || !state.is_newest(&slot.picture))
            })?;
            Some(slot.picture.clone())
        };
        let mut found = free(&state, false);
        if found.is_none() && state.pictures.len() >= PICTURES {
            // The painter has the others and is slow. It misses the newest picture and gets this
            // next one instead; until then it stays with the one that it shows.
            found = free(&state, true);
            if found.is_some() {
                state.newest = None;
                state.tidy(&fits);
            }
        }
        found
    }

    /// Call it after the commands that fill the texture of [`next`](Self::next) have been
    /// submitted. Waits until the graphics card is done with them, and makes this the newest
    /// picture.
    pub fn publish(&mut self) {
        if let Some(finishing) = self.hand_over() {
            finishing.wait();
        }
    }

    /// Like [`publish`](Self::publish), but another thread can do the waiting, while this one
    /// starts with the next picture. Pictures have to be waited for in their order.
    pub fn hand_over(&mut self) -> Option<Finishing> {
        let picture = self.drawing.take()?;
        let exporter = &self.shared.exporter;
        // The copy is made while waiting.
        let is_copied = exporter.copies() || picture.export.is_none();
        let submission = if is_copied {
            None
        } else {
            let commands = system::release(&exporter.0.device, &picture.texture);
            exporter.0.queue.submit(commands)
        };
        self.shared.state.lock().set_busy(&picture, true);
        Some(Finishing {
            shared: self.shared.clone(),
            picture,
            submission,
            is_copied,
        })
    }
}

/// A picture that the graphics card has been told to draw.
#[must_use = "nobody sees the picture until somebody has waited for it"]
pub struct Finishing {
    shared: Arc<Shared>,
    picture: Arc<Picture>,
    submission: Option<wgpu::SubmissionIndex>,
    is_copied: bool,
}

impl Finishing {
    /// Waits until the graphics card is done, and makes this the newest picture.
    pub fn wait(self) {
        let Self {
            shared,
            picture,
            submission,
            is_copied,
        } = self;
        let finished = if is_copied {
            picture.read(&shared.exporter, |_, _| {})
        } else {
            shared.exporter.wait(submission)
        };
        let mut state = shared.state.lock();
        state.set_busy(&picture, false);
        if !finished {
            return;
        }
        state.serial += 1;
        let size = picture.size;
        state.newest = Some(Finished {
            serial: state.serial,
            picture,
        });
        state.tidy(|picture| picture.size == size);
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.rest();
        // Lets wgpu free what is no longer used.
        let _ = self.shared.exporter.0.device.poll(wgpu::PollType::Poll);
    }
}
