//! The pictures of one canvas, and who may use which of them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::elsewhere::{Elsewhere, Memory, Passport, Reply, Sent};
use crate::system::{self, Export, Identity};

/// The painter keeps at most two (the one it shows, and the one before for as long as the
/// graphics card still reads it), and the graphics card may still work on another one. So there is
/// always one left to draw into. The fourth is only made if it is needed.
const PICTURES: usize = 4;

/// More than there are ever, as another process says when it is done with one.
const MOST_PICTURES: usize = 8;

/// More than it can take to hear that a buffer is mapped, once the graphics card is done.
const MAPPING_TIME: Duration = Duration::from_secs(2);

/// How long to wait for the painter to let go of a picture. It takes much less unless the painter is
/// stuck.
const ROOM_TIME: Duration = Duration::from_secs(1);

/// How often in a row that may take too long. After that the pictures do not get there, or no answer
/// comes back, and they are copied.
const MOST_SILENCES: u32 = 3;

/// The largest side that a picture of another process can have.
const MOST_PIXELS_IN_LINE: u32 = 32768;

pub const USAGES: wgpu::TextureUsages = wgpu::TextureUsages::COPY_SRC
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING)
    .union(wgpu::TextureUsages::RENDER_ATTACHMENT);

/// What the pixels of a picture mean. The default is how WebGL draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// Each pixel starts with blue, not with red.
    pub blue_first: bool,
    /// Nothing can be seen through it, whatever the fourth byte of a pixel says.
    pub opaque: bool,
    /// Row 0 is the top one.
    pub upright: bool,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn new_id() -> u64 {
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

    fn create(&self, size: [u32; 2], look: Look) -> Option<Arc<Picture>> {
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
            format: if look.blue_first {
                wgpu::TextureFormat::Bgra8Unorm
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            },
            usage: USAGES,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        if !self.copies() {
            match self.checked(|| system::create(device, &descriptor)) {
                Some(Ok((texture, export))) => {
                    return Some(Picture::new(size, look, texture, Some(export)));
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
        Some(Picture::new(size, look, texture, None))
    }

    /// Lets OpenGL have a picture that nothing was drawn into yet. The next time it may not be told,
    /// as that would undo what OpenGL has drawn.
    pub(crate) fn give_to_opengl(&self, picture: &Picture) -> bool {
        let Contents::Here { texture, .. } = &picture.contents else {
            return false;
        };
        self.finish_with(system::release(&self.0.device, texture), || {})
    }

    /// OpenGL may have a picture again that wgpu has read after it was handed over.
    pub fn give_back(&self, texture: &wgpu::Texture) {
        self.0.queue.submit(system::release(&self.0.device, texture));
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

/// Lets wgpu free what is no longer used. Unlike its own function, this does not end the program if
/// the graphics card is gone.
fn tidy_up(device: &wgpu::Device) {
    match device.as_core() {
        Some(device) => drop(device.poll(wgpu::wgt::PollType::Poll)),
        None => drop(device.poll(wgpu::PollType::Poll)),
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
    pub look: Look,
    contents: Contents,
    /// None if it can only be copied.
    pub export: Option<Export>,
}

enum Contents {
    Here {
        texture: wgpu::Texture,
        copy: Mutex<Copy>,
    },
    /// Drawn in another process, which may have sent a copy.
    Elsewhere(Option<Copied>),
}

/// The rows of a picture, and the number of bytes from one to the next.
pub struct Copied {
    pub bytes: Box<dyn AsRef<[u8]> + Send + Sync>,
    pub pitch: u32,
}

/// The picture in main memory.
#[derive(Default)]
struct Copy {
    buffer: Option<wgpu::Buffer>,
    /// The buffer has the contents of the texture, and can be read.
    filled: bool,
}

impl Picture {
    fn new(
        size: [u32; 2],
        look: Look,
        texture: wgpu::Texture,
        export: Option<Export>,
    ) -> Arc<Self> {
        crate::PICTURES.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            id: new_id(),
            size,
            look,
            contents: Contents::Here {
                texture,
                copy: Mutex::default(),
            },
            export,
        })
    }

    /// None if what the other process says makes no sense.
    fn from_elsewhere(
        id: u64,
        size: [u32; 2],
        look: Look,
        export: Option<Export>,
        copied: Option<Copied>,
    ) -> Option<Arc<Self>> {
        if size.iter().any(|&side| side == 0 || side > MOST_PIXELS_IN_LINE) {
            return None;
        }
        if let Some(Copied { bytes, pitch }) = &copied {
            let bytes = (**bytes).as_ref().len() as u64;
            if *pitch < size[0] * 4
                || pitch % 4 != 0
                || bytes < u64::from(*pitch) * u64::from(size[1])
            {
                return None;
            }
        }
        crate::PICTURES.fetch_add(1, Ordering::Relaxed);
        Some(Arc::new(Self {
            id,
            size,
            look,
            contents: Contents::Elsewhere(copied),
            export,
        }))
    }

    /// Bytes from one row to the next in the copy.
    fn pitch(&self) -> u32 {
        (self.size[0] * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
    }

    /// The contents are about to change.
    fn forget_copy(&self) {
        let Contents::Here { copy, .. } = &self.contents else {
            return;
        };
        let mut copy = copy.lock();
        if std::mem::take(&mut copy.filled)
            && let Some(buffer) = &copy.buffer
        {
            buffer.unmap();
        }
    }

    fn fill_copy(&self, exporter: &Exporter, texture: &wgpu::Texture, copy: &mut Copy) -> bool {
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
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch()),
                    rows_per_image: None,
                },
            },
            texture.size(),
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
    pub fn read(&self, origin: &Origin, read: impl FnOnce(&[u8], u32)) -> bool {
        let (texture, copy, exporter) = match (&self.contents, origin) {
            (Contents::Here { texture, copy }, Origin::Here(exporter)) => (texture, copy, exporter),
            (Contents::Elsewhere(Some(Copied { bytes, pitch })), _) => {
                read((**bytes).as_ref(), *pitch);
                return true;
            }
            _ => return false,
        };
        let mut copy = copy.lock();
        if !self.fill_copy(exporter, texture, &mut copy) {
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

impl Drop for Picture {
    fn drop(&mut self) {
        crate::PICTURES.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What the painter gets to see of a chain. Keeps the newest picture even after the chain is gone.
#[derive(Clone)]
pub struct Front(pub(crate) Arc<Shared>);

/// Where the pictures of a chain are drawn.
pub enum Origin {
    Here(Exporter),
    Elsewhere(Elsewhere),
}

impl Origin {
    /// Whether pictures are copied through main memory instead of being shared.
    pub fn copies(&self) -> bool {
        match self {
            Self::Here(exporter) => exporter.copies(),
            Self::Elsewhere(elsewhere) => elsewhere.copies(),
        }
    }

    /// Gives up on sharing, for good.
    pub fn use_copies(&self) {
        match self {
            Self::Here(exporter) => exporter.use_copies(),
            Self::Elsewhere(elsewhere) => elsewhere.use_copies(),
        }
    }

    pub fn identity(&self) -> Option<Identity> {
        match self {
            Self::Here(exporter) => exporter.identity(),
            Self::Elsewhere(elsewhere) => elsewhere.identity(),
        }
    }
}

pub struct Shared {
    pub id: u64,
    pub origin: Origin,
    state: Mutex<State>,
    /// A picture may be free now.
    freed: Condvar,
}

#[derive(Default)]
struct State {
    pictures: Vec<Slot>,
    /// The picture that was finished last.
    newest: Option<Finished>,
    /// Counts finished pictures.
    serial: u64,
    /// How often in a row nobody let go of a picture in time.
    silences: u32,
}

struct Slot {
    picture: Arc<Picture>,
    /// The painter, or OpenGL on its behalf, reads it. Must not be drawn into.
    held: bool,
    /// The graphics card may still be drawing it.
    busy: bool,
    /// The painter is in another process, and that has the memory already.
    is_known: bool,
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

    fn hold(&mut self, picture: &Picture) {
        let mut slots = self.pictures.iter_mut();
        if let Some(slot) = slots.find(|slot| slot.picture.id == picture.id) {
            slot.held = true;
        }
    }

    fn set_newest(&mut self, picture: Arc<Picture>) {
        self.serial += 1;
        let size = picture.size;
        self.newest = Some(Finished {
            serial: self.serial,
            picture,
        });
        self.tidy(|picture| picture.size == size);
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
        state.silences = 0;
        if let Some(slot) = state
            .pictures
            .iter_mut()
            .find(|slot| slot.picture.id == picture)
        {
            slot.held = false;
        }
        self.freed.notify_all();
        if let Origin::Elsewhere(elsewhere) = &self.origin {
            // The newest one can still be held again.
            let is_newest = matches!(&state.newest, Some(newest) if newest.picture.id == picture);
            drop(state);
            if !is_newest {
                elsewhere.tell(Reply::LetGo(picture));
            }
        }
    }

    /// Whether the picture is still part of the chain.
    pub fn has(&self, picture: u64) -> bool {
        let state = self.state.lock();
        state.pictures.iter().any(|slot| slot.picture.id == picture)
    }
}

impl Front {
    /// Pictures that another process draws. `tell` has to bring what the painter says there, to
    /// [`answer`](Self::answer).
    pub fn elsewhere(tell: impl Fn(Reply) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Shared {
            id: new_id(),
            origin: Origin::Elsewhere(Elsewhere::new(tell)),
            state: Mutex::default(),
            freed: Condvar::new(),
        }))
    }

    /// Takes the next picture from the other process. Nothing of it is trusted.
    pub fn receive(&self, sent: Sent) {
        let Origin::Elsewhere(elsewhere) = &self.0.origin else {
            return;
        };
        let mut state = self.0.state.lock();
        let (export, copied) = match sent.memory {
            Memory::Known => (None, None),
            Memory::Shared(passport) => match passport.open() {
                Some((export, identity)) => {
                    elsewhere.set_identity(identity);
                    (Some(export), None)
                }
                None => return,
            },
            Memory::Copied(copied) => (None, Some(copied)),
        };
        let known = |state: &State| {
            let mut slots = state.pictures.iter();
            let slot = slots.find(|slot| slot.picture.id == sent.picture)?;
            Some(slot.picture.clone())
        };
        let picture = if export.is_none() && copied.is_none() {
            known(&state)
        } else if known(&state).is_some_and(|picture| picture.export.is_some()) && export.is_some()
        {
            // It was there already, and may be in use.
            None
        } else {
            state
                .pictures
                .retain(|slot| slot.picture.id != sent.picture);
            let picture =
                Picture::from_elsewhere(sent.picture, sent.size, sent.look, export, copied);
            if let Some(picture) = &picture {
                state.pictures.push(Slot::new(picture.clone()));
            }
            picture
        };
        let Some(picture) = picture else {
            log::warn!("A picture from another process makes no sense");
            return;
        };
        state.serial += 1;
        let serial = state.serial;
        let id = picture.id;
        let before = state.newest.replace(Finished { picture, serial });
        let passed_over = before.map(|before| before.picture.id).filter(|before| {
            let mut slots = state.pictures.iter();
            *before != id && slots.any(|slot| slot.picture.id == *before && !slot.held)
        });
        state.keep_only(&sent.alive);
        drop(state);
        if let Some(picture) = passed_over {
            elsewhere.tell(Reply::LetGo(picture));
        }
    }

    /// The other process has let go of all pictures but these.
    pub fn keep_only(&self, alive: &[u64]) {
        self.0.state.lock().keep_only(alive);
    }

    /// The pictures that there are, for [`keep_only`](Self::keep_only) in the other process.
    pub fn alive(&self) -> Vec<u64> {
        self.0.state.lock().ids()
    }

    /// From now on the pictures are copied, as the painter cannot open them.
    pub fn use_copies(&self) {
        self.0.origin.use_copies();
    }

    /// Does what the painter in the other process says. There may be a picture to send again then.
    pub fn answer(&self, reply: Reply) -> Option<Sent> {
        match reply {
            Reply::LetGo(picture) => {
                self.0.let_go(picture);
                None
            }
            Reply::UseCopies => {
                self.0.origin.use_copies();
                let newest = self.0.state.lock().newest.clone()?;
                self.0.pack(&newest.picture)
            }
        }
    }
}

impl State {
    fn ids(&self) -> Vec<u64> {
        self.pictures.iter().map(|slot| slot.picture.id).collect()
    }

    fn keep_only(&mut self, alive: &[u64]) {
        let newest = self.newest.as_ref().map(|newest| newest.picture.id);
        self.pictures.retain(|slot| {
            let id = slot.picture.id;
            slot.held || Some(id) == newest || alive.contains(&id)
        });
    }
}

impl Slot {
    fn new(picture: Arc<Picture>) -> Self {
        Self {
            picture,
            held: false,
            busy: false,
            is_known: false,
        }
    }
}

impl Shared {
    /// Gets a finished picture ready for the painter in another process, which holds it from now
    /// on if it is shared.
    fn pack(&self, picture: &Picture) -> Option<Sent> {
        let mut copied = None;
        if self.origin.copies() || picture.export.is_none() {
            picture.read(&self.origin, |bytes, pitch| {
                let bytes = Box::new(bytes.to_vec());
                copied = Some(Memory::Copied(Copied { bytes, pitch }));
            });
            copied.as_ref()?;
        }
        let mut state = self.state.lock();
        let alive = state.ids();
        let mut slots = state.pictures.iter_mut();
        let slot = slots.find(|slot| slot.picture.id == picture.id)?;
        let memory = match copied {
            Some(copied) => copied,
            None if slot.is_known => Memory::Known,
            None => {
                let export = picture.export.as_ref()?;
                Memory::Shared(Passport::new(export, self.origin.identity()?)?)
            }
        };
        if !matches!(memory, Memory::Copied(_)) {
            slot.is_known = true;
            slot.held = true;
        }
        Some(Sent {
            picture: picture.id,
            size: picture.size,
            look: picture.look,
            memory,
            alive,
        })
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
                origin: Origin::Here(exporter.clone()),
                state: Mutex::default(),
                freed: Condvar::new(),
            }),
            drawing: None,
        }
    }

    fn exporter(&self) -> &Exporter {
        match &self.shared.origin {
            Origin::Here(exporter) => exporter,
            Origin::Elsewhere(_) => unreachable!("a chain draws here"),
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
        self.next_like(size, Look::default())
    }

    /// The same for pictures with another look. The texture is `Bgra8Unorm` if blue comes first, and
    /// then it can only be copied from and to: its memory may be that of an `Rgba8Unorm` texture,
    /// the only kind that OpenGL is sure to open.
    pub fn next_like(&mut self, size: [u32; 2], look: Look) -> Option<wgpu::Texture> {
        let copies = self.exporter().copies();
        let fits = |picture: &Picture| {
            picture.size == size && picture.look == look && !(copies && picture.export.is_some())
        };
        if !self.drawing.as_deref().is_some_and(fits) {
            self.drawing = None;
            self.drawing = self.take(fits).or_else(|| {
                if self.shared.state.lock().pictures.len() >= MOST_PICTURES {
                    return None;
                }
                let picture = self.exporter().create(size, look)?;
                let mut state = self.shared.state.lock();
                state.pictures.push(Slot::new(picture.clone()));
                Some(picture)
            });
        }
        let picture = self.drawing.as_ref()?;
        picture.forget_copy();
        match &picture.contents {
            Contents::Here { texture, .. } => Some(texture.clone()),
            Contents::Elsewhere(_) => None,
        }
    }

    /// Waits until [`next`](Self::next) can have a picture, if all that there can be are in use. The
    /// painter may be behind, above all in another process. A page must not go on then as if its
    /// frame had been drawn: it would send frames without end.
    pub fn wait_for_room(&self) {
        let until = Instant::now() + ROOM_TIME;
        let mut state = self.shared.state.lock();
        while self.drawing.is_none()
            && state.pictures.len() >= MOST_PICTURES
            && state.pictures.iter().all(|slot| slot.held || slot.busy)
        {
            if self.shared.freed.wait_until(&mut state, until).timed_out() {
                log::warn!("The painter does not let go of any picture");
                // The graphics card may just be slow.
                if state.pictures.iter().any(|slot| slot.busy) {
                    return;
                }
                state.silences += 1;
                if state.silences >= MOST_SILENCES {
                    log::warn!("From now on pictures of WebGL are copied");
                    self.exporter().use_copies();
                    // The painter has its own hold on the memory.
                    state.pictures.clear();
                    state.silences = 0;
                }
                return;
            }
        }
    }

    /// The picture of [`next`](Self::next).
    pub(crate) fn drawing(&self) -> Option<Arc<Picture>> {
        self.drawing.clone()
    }

    /// Like [`publish`](Self::publish), for a picture that OpenGL has drawn, and is done with.
    pub(crate) fn publish_from_opengl(&mut self) -> Option<Sent> {
        let picture = self.drawing.take()?;
        self.shared.state.lock().set_newest(picture.clone());
        self.shared.pack(&picture)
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
        let exporter = self.exporter();
        // The copy is made while waiting.
        let is_copied = exporter.copies() || picture.export.is_none();
        let submission = if is_copied {
            None
        } else {
            let Contents::Here { texture, .. } = &picture.contents else {
                return None;
            };
            exporter.0.queue.submit(system::release(&exporter.0.device, texture))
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
        self.finish(false, true);
    }

    /// Does the same, and gets the picture ready for a painter in another process.
    pub fn wait_and_pack(self) -> Option<Sent> {
        self.pack(true)
    }

    /// The same without waiting, if it is known that the graphics card is done. While somebody waits,
    /// wgpu lets nobody destroy a texture.
    pub fn pack_finished(self) -> Option<Sent> {
        self.pack(false)
    }

    fn pack(self, waits: bool) -> Option<Sent> {
        let (shared, picture) = (self.shared.clone(), self.picture.clone());
        if !self.finish(true, waits) {
            return None;
        }
        let sent = shared.pack(&picture);
        if !matches!(&sent, Some(Sent { memory: Memory::Known | Memory::Shared(_), .. })) {
            // The painter has nothing that it could let go of.
            shared.let_go(picture.id);
        }
        sent
    }

    /// With `hold`, the picture is the painter's from the moment that it is the newest.
    fn finish(self, hold: bool, waits: bool) -> bool {
        let Self {
            shared,
            picture,
            submission,
            is_copied,
        } = self;
        let finished = if is_copied {
            picture.read(&shared.origin, |_, _| {})
        } else {
            !waits || matches!(&shared.origin, Origin::Here(exporter) if exporter.wait(submission))
        };
        let mut state = shared.state.lock();
        state.set_busy(&picture, false);
        if finished {
            if hold {
                state.hold(&picture);
            }
            state.set_newest(picture);
        }
        drop(state);
        shared.freed.notify_all();
        finished
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.rest();
        tidy_up(&self.exporter().0.device);
    }
}
