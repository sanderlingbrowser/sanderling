/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: WebRender in a process of its own, which has the driver of the graphics card.
//!
//! What pages look like is described by themselves, in display lists, images and fonts. WebRender
//! reads all of that, and hands the result to a driver. So the browser only passes it on, as
//! [`Order`]s. The process draws each frame as soon as it is ready, into a picture that the browser
//! can open too, and the browser copies the newest one into its window.
//!
//! Nothing that comes from there is trusted. It can only show something wrong.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use log::{error, warn};
use paint_api::rendering_context::RenderingContext;
use paint_api::{PaintMessage, PaintProxy, SharedImages, WebRenderExternalImageApi};
use rustc_hash::FxHashMap;
use sanderling_picture::surfaceless::{self, Known, Tell};
use sanderling_picture::{Front, Relay, Reply};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, GenericReceiver, GenericSender, GenericSharedMemory, ReceiveError,
};
use servo_base::id::PainterId;
use servo_canvas_traits::webgl::WebGLContextId;
use webgl::apart::Parcel;
use webgl::webgl_thread::{WebGLFront, WebGLFronts};
use webrender::{
    AddFont, AddFontInstance, AddImage, UpdateImage,
    ClearCache, DebugCommand, ExportedPipelines, MemoryReport, PackedDisplayList,
    PackedTransaction, RenderApi, ResourceUpdate, Transaction,
};
use webrender_api::units::{DeviceIntSize, WorldPoint};
use webrender_api::{
    FontInstanceKey, FontKey, NativeFontHandle,
    Checkpoint, DocumentId, Epoch, ExternalImageId, FramePublishId, FrameReadyParams, HitTestResult,
    IdNamespace, ImageData, ImageDescriptor, ImageKey, NotificationHandler, NotificationRequest,
    PipelineId,
};

use crate::webrender_external_images::{SharedImporter, WebGLExternalImages};

/// Starts the process. It ends when this is dropped.
pub type Start = fn(Content) -> Option<Box<dyn Send>>;

/// All that the process gets.
#[derive(Deserialize, Serialize)]
pub struct Content {
    painter: PainterId,
    orders: GenericReceiver<Order>,
    news: GenericSender<News>,
    answers: GenericSender<Answer>,
    /// The shaders that such a process has compiled before, see [`Shaders`].
    shaders: Option<GenericSharedMemory>,
}

/// What the browser says.
#[derive(Deserialize, Serialize)]
enum Order {
    /// It gets the number 0.
    AddDocument(DeviceIntSize),
    Transaction(DocumentId, PackedTransaction),
    /// How large the next pictures are.
    Size([u32; 2]),
    Image(ExternalImageId, GenericSharedMemory),
    ForgetImage(ExternalImageId),
    Font(FontKey, GenericSharedMemory, u32),
    #[cfg(target_os = "macos")]
    SystemFont(FontKey, NativeFontHandle),
    /// The last part says whether to wait for what is still being prepared.
    HitTest(DocumentId, WorldPoint, bool),
    ExportFonts(IdNamespace),
    ExportPipelines(DocumentId, Vec<PipelineId>, Vec<ImageKey>),
    ReleaseMemory,
    ReportMemory,
    ReleaseTargets,
    LetGo(u64),
    UseCopies,
    /// What a page has drawn with WebGL, and whether it can be see-through.
    Canvas(u64, Option<Parcel>, bool),
    ForgetCanvas(u64),
    End,
}

/// What it asks for.
#[derive(Deserialize, Serialize)]
enum Answer {
    Memory(Box<MemoryReport>),
    HitTest(HitTestResult),
    Fonts(Vec<ResourceUpdate>),
    Pipelines(
        Vec<(PipelineId, Epoch, PackedDisplayList)>,
        Vec<(ImageKey, ImageDescriptor, ImageData)>,
    ),
}

/// What it hears.
#[derive(Deserialize, Serialize)]
enum News {
    /// It can draw, and reads orders from now on.
    Able,
    Picture(Parcel, Epochs),
    /// A frame is ready, and whether there was something to draw.
    Ready(DocumentId, bool),
    /// Whoever has this number wanted to know.
    Reached(u64),
    /// About a picture of WebGL.
    CanvasLetGo(u64, u64),
    CanvasUseCopies(u64),
    /// The driver has compiled a shader.
    Shader(Vec<u8>, Vec<u8>),
}

type Relays = Arc<Mutex<FxHashMap<u64, Relay>>>;

type Epochs = Vec<(PipelineId, DocumentId, Epoch)>;

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

// The browser.

/// WebRender, wherever it is.
pub(crate) enum Api {
    Here(RenderApi),
    Apart(Link),
}

impl Api {
    pub(crate) fn hit_test(&self, document: DocumentId, point: WorldPoint) -> HitTestResult {
        match self {
            Self::Here(api) => api.hit_test(document, point),
            Self::Apart(link) => link.hit_test(document, point, false),
        }
    }

    /// For when [`Self::hit_test`] found no page. The process may only just have started, and then
    /// the first clicks would be lost. None if there is nothing to wait for.
    pub(crate) fn hit_test_when_ready(
        &self,
        document: DocumentId,
        point: WorldPoint,
    ) -> Option<HitTestResult> {
        match self {
            Self::Here(_) => None,
            Self::Apart(link) => Some(link.hit_test(document, point, true)),
        }
    }

    pub(crate) fn send_transaction(&mut self, document: DocumentId, mut transaction: Transaction) {
        match self {
            Self::Here(api) => api.send_transaction(document, transaction),
            Self::Apart(link) => {
                link.pass_on_canvases(&transaction.resource_updates);
                let ledger = &mut link.ledger;
                let orders = &link.orders;
                transaction.resource_updates.retain(|update| ledger.note(update, orders));
                let packed = transaction.pack(|request| lock(&link.waiting).add(request));
                link.say(Order::Transaction(document, packed));
            },
        }
    }

    pub(crate) fn export_fonts(&self, namespace: IdNamespace) -> Vec<ResourceUpdate> {
        match self {
            Self::Here(api) => api.export_fonts(namespace),
            Self::Apart(link) => match link.ask(Order::ExportFonts(namespace)) {
                Some(Answer::Fonts(fonts)) => fonts,
                _ => Vec::new(),
            },
        }
    }

    pub(crate) fn export_pipelines(
        &self,
        document: DocumentId,
        pipelines: Vec<PipelineId>,
        images: Vec<ImageKey>,
    ) -> Option<ExportedPipelines> {
        let link = match self {
            Self::Here(api) => return api.export_pipelines(document, pipelines, images),
            Self::Apart(link) => link,
        };
        match link.ask(Order::ExportPipelines(document, pipelines, images))? {
            Answer::Pipelines(lists, images) => Some(ExportedPipelines {
                display_lists: (lists.into_iter())
                    .map(|(pipeline, epoch, list)| (pipeline, epoch, list.unpack()))
                    .collect(),
                images,
            }),
            _ => None,
        }
    }

    pub(crate) fn release_memory(&self) {
        match self {
            Self::Here(api) => api.notify_memory_pressure(),
            Self::Apart(link) => link.say(Order::ReleaseMemory),
        }
    }

    pub(crate) fn release_targets(&self) {
        match self {
            Self::Here(api) => release_targets(api),
            Self::Apart(link) => link.say(Order::ReleaseTargets),
        }
    }

    /// The other process counts its memory itself, with what is in the graphics driver.
    pub(crate) fn report_memory(
        &self,
        ops: impl FnOnce() -> wr_malloc_size_of::MallocSizeOfOps,
    ) -> MemoryReport {
        match self {
            Self::Here(api) => api.report_memory(ops()),
            Self::Apart(link) => match link.ask(Order::ReportMemory) {
                Some(Answer::Memory(report)) => *report,
                _ => MemoryReport::default(),
            },
        }
    }

    pub(crate) fn save_capture(&self, path: std::path::PathBuf) {
        if let Self::Here(api) = self {
            api.save_capture(path, webrender::CaptureBits::all());
        }
    }

    pub(crate) fn stop(&self) {
        if let Self::Here(api) = self {
            api.stop_render_backend();
            api.shut_down(true);
        }
    }

    pub(crate) fn link(&self) -> Option<&Link> {
        match self {
            Self::Here(_) => None,
            Self::Apart(link) => Some(link),
        }
    }
}

fn release_targets(api: &RenderApi) {
    api.send_debug_cmd(DebugCommand::ClearCaches(ClearCache::RENDER_TARGETS));
}

/// The fonts and images of all pages, in case another process has to go on. The pages only have to
/// say again where they go.
#[derive(Default)]
pub(crate) struct Ledger {
    fonts: FxHashMap<FontKey, Font>,
    instances: FxHashMap<FontInstanceKey, AddFontInstance>,
    images: FxHashMap<ImageKey, (ImageDescriptor, ImageData)>,
}

enum Font {
    Memory(GenericSharedMemory, u32),
    File(NativeFontHandle),
}

impl Ledger {
    /// Whether the update still has to be sent. Fonts go on their own, in shared memory.
    fn note(&mut self, update: &ResourceUpdate, orders: &Orders) -> bool {
        match update {
            ResourceUpdate::AddFont(AddFont::Raw(key, bytes, index)) => {
                let font = Font::Memory(GenericSharedMemory::from_bytes(bytes), *index);
                font.send(*key, orders);
                self.fonts.insert(*key, font);
                return false;
            },
            ResourceUpdate::AddFont(AddFont::Native(key, handle)) => {
                let font = Font::File(handle.clone());
                font.send(*key, orders);
                self.fonts.insert(*key, font);
                return false;
            },
            ResourceUpdate::DeleteFont(key) => {
                self.fonts.remove(key);
            },
            ResourceUpdate::AddFontInstance(instance) => {
                self.instances.insert(instance.key, instance.clone());
            },
            ResourceUpdate::DeleteFontInstance(key) => {
                self.instances.remove(key);
            },
            ResourceUpdate::AddImage(AddImage { key, descriptor, data, .. }) |
            ResourceUpdate::UpdateImage(UpdateImage { key, descriptor, data, .. }) => {
                self.images.insert(*key, (*descriptor, data.clone()));
            },
            ResourceUpdate::DeleteImage(key) => {
                self.images.remove(key);
            },
            _ => {},
        }
        true
    }

    /// Gives all of it to another one, and notes it there.
    pub(crate) fn hand_over(self, transaction: &mut Transaction) {
        let fonts = self.fonts.into_iter().map(|(key, font)| {
            ResourceUpdate::AddFont(match font {
                Font::Memory(bytes, index) => AddFont::Raw(key, Arc::new(bytes.to_vec()), index),
                Font::File(handle) => AddFont::Native(key, handle),
            })
        });
        let mut updates: Vec<_> = fonts.collect();
        updates.extend(self.instances.into_values().map(ResourceUpdate::AddFontInstance));
        updates.extend(self.images.into_iter().map(|(key, (descriptor, data))| {
            ResourceUpdate::AddImage(AddImage { key, descriptor, data, tiling: None })
        }));
        transaction.update_resources(updates);
    }

    /// The images in memory that is shared with pages.
    pub(crate) fn shared_images(&self) -> impl Iterator<Item = ExternalImageId> {
        self.images.values().filter_map(|(_, data)| match data {
            ImageData::External(image) => Some(image.id),
            _ => None,
        })
    }
}

impl Font {
    fn send(&self, key: FontKey, orders: &Orders) {
        match self {
            Self::Memory(bytes, index) => orders.say(Order::Font(key, bytes.clone(), *index)),
            // There the font has to be found by its name, and the process may read fonts.
            #[cfg(target_os = "macos")]
            Self::File(handle) => orders.say(Order::SystemFont(key, handle.clone())),
            // The other process cannot open files.
            #[cfg(not(target_os = "macos"))]
            Self::File(handle) => match std::fs::read(&handle.path) {
                Ok(bytes) => {
                    let bytes = GenericSharedMemory::from_bytes(&bytes);
                    orders.say(Order::Font(key, bytes, handle.index));
                },
                Err(error) => warn!("Could not read a font: {error}"),
            },
        }
    }
}

/// Those who want to know when a transaction has come so far.
#[derive(Default)]
struct Waiting {
    last: u64,
    requests: FxHashMap<u64, NotificationRequest>,
}

impl Waiting {
    fn add(&mut self, request: NotificationRequest) -> u64 {
        self.last += 1;
        self.requests.insert(self.last, request);
        self.last
    }
}

/// Says something to the process, from any thread.
#[derive(Clone)]
pub(crate) struct Orders(Arc<Mutex<GenericSender<Order>>>);

impl Orders {
    fn say(&self, order: Order) {
        let _ = lock(&self.0).send(order);
    }

    pub(crate) fn forget_image(&self, id: ExternalImageId) {
        self.say(Order::ForgetImage(id));
    }
}

/// The way to the process.
pub(crate) struct Link {
    orders: Orders,
    answers: GenericReceiver<Answer>,
    waiting: Arc<Mutex<Waiting>>,
    front: Front,
    /// What the newest picture shows.
    newest: Arc<Mutex<Epochs>>,
    /// What the window shows.
    shown: Epochs,
    /// Where the pictures of WebGL come from.
    canvases: WebGLFronts,
    relays: Relays,
    pub(crate) ledger: Ledger,
    follower: Option<JoinHandle<()>>,
    _process: Box<dyn Send>,
}

impl Link {
    /// None if there cannot be such a process, or if it cannot share pictures with this one.
    pub(crate) fn new(
        start: Start,
        painter: PainterId,
        paint_proxy: PaintProxy,
        size: DeviceIntSize,
        canvases: WebGLFronts,
    ) -> Option<(Self, DocumentId)> {
        let shaders = Shaders::new();
        let (orders, orders_there) = generic_channel::channel()?;
        let (news_there, news) = generic_channel::channel()?;
        let (answers_there, answers) = generic_channel::channel()?;
        let process = start(Content {
            painter,
            orders: orders_there,
            news: news_there,
            answers: answers_there,
            shaders: shaders.read(),
        })?;
        let orders = Orders(Arc::new(Mutex::new(orders)));
        orders.say(Order::AddDocument(size));
        let document = DocumentId::new(painter.into(), 0);
        let replies = orders.clone();
        let front = Front::elsewhere(move |reply| {
            replies.say(match reply {
                Reply::LetGo(picture) => Order::LetGo(picture),
                Reply::UseCopies => Order::UseCopies,
            });
        });
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let newest = Arc::new(Mutex::new(Epochs::new()));
        let relays = Relays::default();
        let follower = Follower {
            relays: relays.clone(),
            painter,
            paint_proxy,
            front: front.clone(),
            waiting: waiting.clone(),
            newest: newest.clone(),
            shaders,
        };
        let follower = thread::Builder::new()
            .name("PaintNews".to_owned())
            .spawn(move || follower.run(news))
            .inspect_err(|error| error!("No thread for what is drawn: {error}"))
            .ok()?;
        let link = Self {
            orders,
            answers,
            waiting,
            front,
            newest,
            shown: Epochs::new(),
            canvases,
            relays,
            ledger: Ledger::default(),
            follower: Some(follower),
            _process: process,
        };
        Some((link, document))
    }

    /// WebGL draws in a third process, and its pictures come here first.
    fn pass_on_canvases(&self, updates: &[ResourceUpdate]) {
        for update in updates {
            let data = match update {
                ResourceUpdate::AddImage(image) => &image.data,
                ResourceUpdate::UpdateImage(image) => &image.data,
                ResourceUpdate::DeleteImage(_) => {
                    self.forget_canvases();
                    continue;
                },
                _ => continue,
            };
            let ImageData::External(image) = data else {
                continue;
            };
            let canvas = image.id.0;
            let front = self.canvases.read().get(&WebGLContextId(canvas)).cloned();
            let Some(front) = front else {
                continue;
            };
            let mut relays = lock(&self.relays);
            let is_new = !relays.contains_key(&canvas);
            let relay = relays.entry(canvas).or_insert_with(|| Relay::new(front.pictures));
            let parcel = relay.next().and_then(Parcel::pack);
            if is_new || parcel.is_some() {
                self.say(Order::Canvas(canvas, parcel, front.alpha));
            }
        }
    }

    fn forget_canvases(&self) {
        let canvases = self.canvases.read();
        lock(&self.relays).retain(|canvas, _| {
            let is_there = canvases.contains_key(&WebGLContextId(*canvas));
            if !is_there {
                self.say(Order::ForgetCanvas(*canvas));
            }
            is_there
        });
    }

    fn say(&self, order: Order) {
        self.orders.say(order);
    }

    fn ask(&self, order: Order) -> Option<Answer> {
        self.say(order);
        self.answers.recv().ok()
    }

    fn hit_test(&self, document: DocumentId, point: WorldPoint, waits: bool) -> HitTestResult {
        match self.ask(Order::HitTest(document, point, waits)) {
            Some(Answer::HitTest(result)) => result,
            _ => HitTestResult::default(),
        }
    }

    pub(crate) fn orders(&self) -> Orders {
        self.orders.clone()
    }

    pub(crate) fn set_size(&self, size: [u32; 2]) {
        self.say(Order::Size(size));
    }

    pub(crate) fn add_image(&self, id: ExternalImageId, pixels: &GenericSharedMemory) {
        self.say(Order::Image(id, pixels.clone()));
    }

    /// Copies the newest picture into the window, whose context is current.
    pub(crate) fn show(&mut self, context: &dyn RenderingContext, importer: &SharedImporter) {
        // First, so that a picture that comes meanwhile is not taken for one that was shown.
        let shown = lock(&self.newest).clone();
        let mut importer = importer.borrow_mut();
        let importer = importer.get_or_insert_with(|| {
            sanderling_picture::Importer::new(context.glow_gl_api(), &|name| {
                context.get_proc_address(name)
            })
        });
        if importer.show(&self.front, context.size().height as i32) {
            self.shown = shown;
        }
    }

    pub(crate) fn current_epoch(&self, document: DocumentId, pipeline: PipelineId) -> Option<Epoch> {
        let mut shown = self.shown.iter();
        shown.find(|(of, on, _)| (*of, *on) == (pipeline, document)).map(|(.., epoch)| *epoch)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.say(Order::End);
        if let Some(follower) = self.follower.take() {
            let _ = follower.join();
        }
    }
}

/// The next message, or None when the other process is gone. One that cannot be read is left out, as
/// a picture that is missing is better than a new process.
fn next<T: Serialize + for<'a> Deserialize<'a>>(
    receiver: &GenericReceiver<T>,
    errors: &mut u32,
) -> Option<T> {
    loop {
        let error = match receiver.recv() {
            Ok(message) => return Some(message),
            Err(ReceiveError::Disconnected) => return None,
            Err(error) => error,
        };
        error!("The process that draws pages and the browser: {error}");
        *errors += 1;
        if *errors >= MOST_ERRORS {
            return None;
        }
    }
}

/// More than can be a mistake.
const MOST_ERRORS: u32 = 20;

/// Hands what the process says to the painter.
struct Follower {
    painter: PainterId,
    paint_proxy: PaintProxy,
    front: Front,
    waiting: Arc<Mutex<Waiting>>,
    newest: Arc<Mutex<Epochs>>,
    shaders: Shaders,
    relays: Relays,
}

impl Follower {
    fn run(self, news: GenericReceiver<News>) {
        let mut was_able = false;
        let mut errors = 0;
        while let Some(news) = next(&news, &mut errors) {
            match news {
                News::Able => was_able = true,
                News::Picture(parcel, epochs) => {
                    if let Some(sent) = parcel.unpack() {
                        self.front.receive(sent);
                        *lock(&self.newest) = epochs;
                    }
                },
                News::Ready(document, is_drawn) => self.paint_proxy.send(
                    PaintMessage::NewWebRenderFrameReady(self.painter, document, is_drawn),
                ),
                News::CanvasLetGo(canvas, picture) => {
                    if let Some(relay) = lock(&self.relays).get(&canvas) {
                        relay.answer(Reply::LetGo(picture));
                    }
                },
                News::CanvasUseCopies(canvas) => {
                    if let Some(relay) = lock(&self.relays).get(&canvas) {
                        relay.answer(Reply::UseCopies);
                    }
                },
                News::Shader(key, value) => self.shaders.add(&key, &value),
                News::Reached(number) => {
                    let request = lock(&self.waiting).requests.remove(&number);
                    if let Some(request) = request {
                        request.notify();
                    }
                },
            }
        }
        // The others hear that nothing comes any more.
        lock(&self.waiting).requests.clear();
        self.paint_proxy.send(PaintMessage::DrawingProcessEnded(self.painter, was_able));
    }
}

/// The compiled shaders. The driver cannot have files of its own where it is, and without them every
/// page would wait for its shaders again after each start. The browser does not look into them: they
/// come from such a process, and only go to the next one.
///
/// They are in a file, and in memory for as long as the browser runs, for the next window. Without a
/// file, as in private windows, that is all.
struct Shaders(Option<PathBuf>);

/// None until the file has been read.
static SHADERS: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// More than all pages need.
const MOST_SHADERS: usize = 32 << 20;
/// Much more than one has.
const LARGEST_SHADER: usize = 8 << 20;

impl Shaders {
    fn new() -> Self {
        // Private windows leave nothing behind.
        let is_private = std::env::var_os("MESA_SHADER_CACHE_DISABLE").is_some();
        let folder = servo_config::opts::get().config_dir.clone().filter(|_| !is_private);
        Self(folder.map(|folder| folder.join("page-shaders")))
    }

    fn read_file(&self) -> Option<Vec<u8>> {
        let path = self.0.as_ref()?;
        if std::fs::metadata(path).ok()?.len() > MOST_SHADERS as u64 {
            // Many of them are for a driver that is gone.
            let _ = std::fs::remove_file(path);
            return None;
        }
        std::fs::read(path).ok()
    }

    fn read(&self) -> Option<GenericSharedMemory> {
        let mut shaders = lock(&SHADERS);
        let shaders = shaders.get_or_insert_with(|| self.read_file().unwrap_or_default());
        (!shaders.is_empty()).then(|| GenericSharedMemory::from_bytes(shaders))
    }

    /// In one piece, as there may be another browser with this file.
    fn add(&self, key: &[u8], value: &[u8]) {
        let (Ok(key_size), Ok(size)) = (u32::try_from(key.len()), u32::try_from(value.len()))
        else {
            return;
        };
        let mut shaders = lock(&SHADERS);
        let shaders = shaders.get_or_insert_default();
        // Whoever has taken over the process must not fill the memory or the disk. A file that has
        // become too large goes when the browser starts again.
        if shaders.len() > MOST_SHADERS || key.len() + value.len() > LARGEST_SHADER {
            return;
        }
        let start = shaders.len();
        for part in [&key_size.to_le_bytes()[..], &size.to_le_bytes(), key, value] {
            shaders.extend_from_slice(part);
        }
        let Some(path) = &self.0 else {
            return;
        };
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
        if let Err(error) = file.and_then(|mut file| file.write_all(&shaders[start..])) {
            warn!("Could not keep a shader: {error}");
        }
    }
}

/// Takes the file apart again. Whatever is cut off at the end is left out.
fn split_shaders(mut bytes: &[u8]) -> Known {
    let mut found = HashMap::new();
    while let Some((sizes, rest)) = bytes.split_first_chunk::<8>() {
        let [a, b, c, d, e, f, g, h] = *sizes;
        let key_size = u32::from_le_bytes([a, b, c, d]) as usize;
        let size = u32::from_le_bytes([e, f, g, h]) as usize;
        let Some((key, rest)) = rest.split_at_checked(key_size) else {
            break;
        };
        let Some((value, rest)) = rest.split_at_checked(size) else {
            break;
        };
        found.insert(key.into(), value.into());
        bytes = rest;
    }
    found
}

// The process with the driver.

/// What the thread that draws has to do.
enum Task {
    Ready(DocumentId, bool),
    Size([u32; 2]),
    /// There may be a picture to draw into again.
    Again,
    /// The browser has not got the last picture.
    DrawAgain,
    /// A canvas is gone.
    Clean,
    ReportMemory(mpsc::Sender<MemoryReport>),
    End,
}

type SharedNews = Arc<Mutex<GenericSender<News>>>;

struct Teller(SharedNews, u64);

impl NotificationHandler for Teller {
    fn notify(&self, _: Checkpoint) {
        let _ = lock(&self.0).send(News::Reached(self.1));
    }
}

#[derive(Clone)]
struct Notifier(mpsc::Sender<Task>);

impl webrender_api::RenderNotifier for Notifier {
    fn clone(&self) -> Box<dyn webrender_api::RenderNotifier> {
        Box::new(Clone::clone(self))
    }

    fn wake_up(&self, _: bool) {}

    fn new_frame_ready(&self, document: DocumentId, _: FramePublishId, frame: &FrameReadyParams) {
        let _ = self.0.send(Task::Ready(document, frame.render));
    }
}

struct Images {
    images: SharedImages,
    /// The one that WebRender reads at the moment.
    locked: Option<Arc<GenericSharedMemory>>,
    canvases: WebGLExternalImages,
}

impl webrender_api::ExternalImageHandler for Images {
    fn lock(&mut self, id: ExternalImageId, _: u8, _: bool) -> webrender_api::ExternalImage<'_> {
        self.locked = self.images.get(&id);
        if self.locked.is_none() {
            let (source, size) = self.canvases.lock(id.0);
            let webrender_api::ExternalImageSource::NativeTexture(texture) = source else {
                unreachable!("pictures of canvases are textures");
            };
            return webrender_api::ExternalImage {
                uv: paint_api::rows(size, self.canvases.is_upright(id.0)),
                source: webrender_api::ExternalImageSource::NativeTexture(texture),
            };
        }
        webrender_api::ExternalImage {
            uv: webrender_api::units::TexelRect::invalid(),
            source: match &self.locked {
                Some(pixels) => webrender_api::ExternalImageSource::RawData(pixels),
                None => webrender_api::ExternalImageSource::Invalid,
            },
        }
    }

    fn unlock(&mut self, id: ExternalImageId, _: u8) {
        if self.locked.take().is_none() {
            self.canvases.unlock(id.0);
        }
    }
}

/// Keeps whole programs for drivers that cannot be given their shaders.
struct Programs {
    known: Known,
    tell: Tell,
    /// Drivers only take what the same version has made.
    version: String,
}

impl Programs {
    fn key(&self, digest: &webrender::ProgramSourceDigest) -> Box<[u8]> {
        format!("{} {digest}", self.version).into_bytes().into()
    }
}

impl webrender::ProgramCacheObserver for Programs {
    fn save_shaders_to_disk(&self, programs: Vec<Arc<webrender::ProgramBinary>>) {
        for program in programs {
            let (format, bytes) = program.format_and_bytes();
            let value = [&format.to_le_bytes(), bytes].concat();
            (self.tell)(&self.key(program.source_digest()), &value);
        }
    }

    fn set_startup_shaders(&self, _: Vec<Arc<webrender::ProgramBinary>>) {}

    fn try_load_shader_from_disk(
        &self,
        digest: &webrender::ProgramSourceDigest,
        cache: &Rc<webrender::ProgramCache>,
    ) {
        let value = self.known.get(&self.key(digest));
        if let Some((format, bytes)) = value.and_then(|value| value.split_first_chunk()) {
            let format = u32::from_le_bytes(*format);
            let program =
                webrender::ProgramBinary::from_kept(bytes.to_vec(), format, digest.clone());
            cache.load_program_binary(Arc::new(program));
        }
    }

    fn notify_program_binary_failed(&self, _: &Arc<webrender::ProgramBinary>) {
        warn!("The driver did not take a program that it has made before");
    }
}

/// How long nothing has to happen before shaders are prepared. Each can take a tenth of a second.
const PAUSE: Duration = Duration::from_millis(150);

/// Draws until the browser says that it is no longer needed, or is gone.
#[expect(unsafe_code)]
pub fn serve(content: Content) {
    let Content { painter, orders, news, answers, shaders } = content;
    let news = Arc::new(Mutex::new(news));
    // Both take a while.
    let exporters = thread::spawn(surfaceless::exporters);
    let context = match surfaceless::Context::new() {
        Ok(context) => Rc::new(context),
        Err(error) => return error!("Pages are not drawn in a process of their own: {error}"),
    };
    let listener = news.clone();
    let not_used = context.use_shaders(
        shaders.map(|bytes| split_shaders(&bytes)).unwrap_or_default(),
        Box::new(move |key, value| {
            let _ = lock(&listener).send(News::Shader(key.to_vec(), value.to_vec()));
        }),
    );
    // SAFETY: the context is current on this thread, and stays so.
    let gl = unsafe { gleam::gl::GlFns::load_with(|name| context.load(name)) };
    let programs = not_used.map(|(known, tell)| {
        let mut version = gl.get_string(gleam::gl::RENDERER) + &gl.get_string(gleam::gl::VERSION);
        // Windows on ARM can also run the browser for x64, with another driver that may say the same.
        if cfg!(all(windows, target_arch = "aarch64")) {
            version += " for ARM";
        }
        webrender::ProgramCache::new(Some(Box::new(Programs { known, tell, version })))
    });
    let (sender, tasks) = mpsc::channel();
    let notifier = Box::new(Notifier(sender.clone()));
    let (mut renderer, api) =
        crate::painter::start_webrender(gl, notifier, painter, programs);
    let images = SharedImages::default();
    let canvases = WebGLFronts::default();
    let importer = SharedImporter::default();
    let drawing = context.clone();
    renderer.set_external_image_handler(Box::new(Images {
        images: images.clone(),
        locked: None,
        canvases: WebGLExternalImages::new(
            Box::new(move || surfaceless::importer(&drawing)),
            canvases.clone(),
            importer.clone(),
        ),
    }));
    let api = api.create_api_by_client(painter.into());
    let exporters = exporters.join().unwrap_or_default();
    let mut canvas = match surfaceless::canvas(&context, exporters) {
        Ok(canvas) => canvas,
        Err(error) => return error!("Pages are not drawn in a process of their own: {error}"),
    };
    let _ = lock(&news).send(News::Able);
    let reader = Reader {
        document: DocumentId::new(painter.into(), 0),
        api,
        orders,
        answers,
        images,
        canvases,
        front: canvas.front(),
        news: news.clone(),
        tasks: sender,
    };
    let reader = thread::Builder::new().name("PaintOrders".to_owned()).spawn(move || reader.run());
    if let Err(error) = reader {
        return error!("No thread for orders: {error}");
    }

    let mut size = [1, 1];
    let mut ready = Vec::new();
    let mut is_warm = false;
    let mut must_draw = false;
    loop {
        // Shaders that nearly every page needs are made while there is nothing else to do.
        let first = match tasks.recv_timeout(if is_warm { Duration::MAX } else { PAUSE }) {
            Ok(task) => task,
            Err(mpsc::RecvTimeoutError::Timeout) if !is_warm => {
                is_warm = !renderer.warm_up();
                continue;
            },
            _ => match tasks.recv() {
                Ok(task) => task,
                Err(_) => return,
            },
        };
        for task in std::iter::once(first).chain(tasks.try_iter()) {
            match task {
                Task::Ready(document, is_drawn) => ready.push((document, is_drawn)),
                Task::Size(new) => size = new,
                Task::Again => {},
                Task::DrawAgain => must_draw = true,
                Task::Clean => {
                    if let Some(importer) = &mut *importer.borrow_mut() {
                        importer.clean();
                    }
                },
                Task::ReportMemory(sender) => {
                    let _ = sender.send(renderer.report_memory(std::ptr::null_mut()));
                },
                // Drivers do not always survive an orderly end.
                Task::End => std::process::exit(0),
            }
        }
        if ready.is_empty() && !must_draw {
            continue;
        }
        renderer.update();
        if must_draw || ready.iter().any(|(_, is_drawn)| *is_drawn) {
            match canvas.begin(size) {
                Ok(Some(_)) => {},
                // The browser has all of them, and lets go of one soon.
                Ok(None) => continue,
                Err(error) => {
                    error!("Drawing a page failed: {error}");
                    std::process::exit(1);
                },
            }
            must_draw = false;
            let [width, height] = size.map(|side| side as i32);
            if let Err(errors) = renderer.render(DeviceIntSize::new(width, height), 0) {
                warn!("Drawing a page: {errors:?}");
            }
            if let Some(parcel) = canvas.end().and_then(Parcel::pack) {
                let _ = lock(&news).send(News::Picture(parcel, renderer.current_epochs()));
            }
        }
        let news = lock(&news);
        for (document, is_drawn) in ready.drain(..) {
            let _ = news.send(News::Ready(document, is_drawn));
        }
    }
}

/// Reads what the browser says, so that it does not wait for the drawing.
struct Reader {
    document: DocumentId,
    api: RenderApi,
    orders: GenericReceiver<Order>,
    answers: GenericSender<Answer>,
    images: SharedImages,
    canvases: WebGLFronts,
    /// None if the pictures are copied.
    front: Option<Front>,
    news: SharedNews,
    tasks: mpsc::Sender<Task>,
}

impl Reader {
    fn run(mut self) {
        let mut errors = 0;
        while let Some(order) = next(&self.orders, &mut errors) {
            if let Order::End = order {
                break;
            }
            self.carry_out(order);
        }
        let _ = self.tasks.send(Task::End);
    }

    fn answer(&self, answer: Answer) {
        let _ = self.answers.send(answer);
    }

    fn carry_out(&mut self, order: Order) {
        match order {
            Order::AddDocument(size) => {
                self.api.add_document_with_id(size, 0);
            },
            Order::Transaction(document, packed) => {
                let transaction =
                    packed.unpack(|number| Box::new(Teller(self.news.clone(), number)));
                self.api.send_transaction(document, transaction);
            },
            Order::Size(size) => {
                let _ = self.tasks.send(Task::Size(size));
            },
            Order::Image(id, pixels) => self.images.insert(id, Arc::new(pixels)),
            Order::ForgetImage(id) => self.images.remove(&id),
            Order::Font(key, bytes, index) => {
                let mut transaction = Transaction::new();
                transaction.add_raw_font(key, bytes.to_vec(), index);
                self.api.send_transaction(self.document, transaction);
            },
            #[cfg(target_os = "macos")]
            Order::SystemFont(key, handle) => {
                let mut transaction = Transaction::new();
                transaction.add_native_font(key, handle);
                self.api.send_transaction(self.document, transaction);
            },
            Order::HitTest(document, point, waits) => {
                if waits {
                    self.api.flush_scene_builder();
                }
                self.answer(Answer::HitTest(self.api.hit_test(document, point)));
            },
            Order::ExportFonts(namespace) => {
                self.answer(Answer::Fonts(self.api.export_fonts(namespace)));
            },
            Order::ExportPipelines(document, pipelines, images) => {
                let exported =
                    self.api.export_pipelines(document, pipelines, images).unwrap_or_default();
                let lists = exported.display_lists.into_iter();
                let lists = lists
                    .map(|(pipeline, epoch, list)| (pipeline, epoch, PackedDisplayList::new(list)))
                    .collect();
                self.answer(Answer::Pipelines(lists, exported.images));
            },
            Order::ReleaseMemory => self.api.notify_memory_pressure(),
            Order::ReportMemory => {
                let ops = wr_malloc_size_of::MallocSizeOfOps::new(servo_allocator::usable_size, None);
                let mut report = self.api.report_memory(ops);
                let (sender, receiver) = mpsc::channel();
                let _ = self.tasks.send(Task::ReportMemory(sender));
                if let Ok(drawing) = receiver.recv() {
                    report += drawing;
                }
                self.answer(Answer::Memory(Box::new(report)));
            },
            Order::ReleaseTargets => release_targets(&self.api),
            Order::LetGo(picture) => {
                if let Some(front) = &self.front {
                    front.answer(Reply::LetGo(picture));
                }
                let _ = self.tasks.send(Task::Again);
            },
            Order::UseCopies => {
                if let Some(front) = self.front.take() {
                    front.use_copies();
                    let _ = self.tasks.send(Task::DrawAgain);
                }
            },
            Order::Canvas(canvas, parcel, alpha) => {
                let mut canvases = self.canvases.write();
                let front = canvases.entry(WebGLContextId(canvas)).or_insert_with(|| {
                    let news = self.news.clone();
                    let pictures = Front::elsewhere(move |reply| {
                        let _ = lock(&news).send(match reply {
                            Reply::LetGo(picture) => News::CanvasLetGo(canvas, picture),
                            Reply::UseCopies => News::CanvasUseCopies(canvas),
                        });
                    });
                    WebGLFront { pictures, alpha }
                });
                if let Some(sent) = parcel.and_then(Parcel::unpack) {
                    front.pictures.receive(sent);
                }
            },
            Order::ForgetCanvas(canvas) => {
                self.canvases.write().remove(&WebGLContextId(canvas));
                let _ = self.tasks.send(Task::Clean);
            },
            Order::End => {},
        }
    }
}
