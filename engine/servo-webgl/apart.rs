/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: WebGL in a process of its own, which has the driver of the graphics card.
//!
//! Whatever a page draws goes through the driver, a large program that was not made for strangers.
//! So the browser does not have it for WebGL. It starts a process ([`serve`]) when a page asks for
//! the first context, and ends it some time after the last one has gone. Pages send their commands
//! there without the browser.
//!
//! The browser only hears which pictures are finished, and hands them to the painter. Nothing that
//! comes from there is trusted: that process can only change its own contexts, and images that a
//! page gave to one of them.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};

use log::{error, warn};
use paint_api::{
    CrossProcessPaintApi, ImageUpdate, SerializableImageData, WebRenderExternalImageIdManager,
    WebRenderImageHandlerType,
};
use rustc_hash::FxHashMap;
use sanderling_picture::{Copied, Finishing, Front, Look, Memory, Reply, Sent};
use serde::{Deserialize, Serialize};
use servo_base::Epoch;
use servo_base::generic_channel::{
    self, GenericReceiver, GenericSender, GenericSharedMemory, SystemHandle,
};
use servo_canvas_traits::webgl::{WebGLContextId, WebGLMsg, browsers_word, set_browsers_word};
use smallvec::{SmallVec, smallvec};
use webrender_api::{ImageDescriptor, ImageKey};

use crate::webgl_thread::{WebGLFront, WebGLFronts, WebGLThread, external_image_data, image_descriptor};

/// How often the process can crash. After that, pages get no more WebGL until the browser starts
/// again.
const MOST_CRASHES: u32 = 20;
/// More contexts than all pages together have.
const MOST_CONTEXTS: usize = 4096;

/// How much can be on its way to the process. One that works takes everything at once, or at least
/// while it draws nothing.
const MOST_WAITING: usize = 4096;

/// Starts the process. It ends when this is dropped.
pub type Start = fn(Content) -> Option<Box<dyn Send>>;

/// All that the process gets.
#[derive(Deserialize, Serialize)]
pub struct Content {
    messages: GenericReceiver<WebGLMsg>,
    /// See [`browsers_word`].
    word: u64,
    /// Where contexts send their commands: to the process itself.
    sender: GenericSender<WebGLMsg>,
    news: GenericSender<News>,
    replies: GenericReceiver<Answer>,
    /// What such a process has made of shaders before.
    shaders: Option<GenericSharedMemory>,
}

/// What the browser hears.
#[derive(Deserialize, Serialize)]
pub(crate) enum News {
    Made { context: WebGLContextId, alpha: bool },
    Removed(WebGLContextId),
    Picture(WebGLContextId, Parcel),
    /// The chain has let go of all pictures but these.
    Alive(WebGLContextId, Vec<u64>),
    /// With the proof that the page got with the name.
    AddImage(WebGLContextId, ImageKey, u64, [i32; 2]),
    UpdateImage(WebGLContextId, [i32; 2], Shown),
    /// The painter should look at the last picture again.
    Again(WebGLContextId),
    /// There are no contexts any more, after so many pages asked for one.
    Idle(u64),
    /// What the driver has made of all shaders so far.
    Shaders(GenericSharedMemory),
}

/// What the browser says.
#[derive(Deserialize, Serialize)]
enum Answer {
    LetGo(WebGLContextId, u64),
    UseCopies(WebGLContextId),
    End,
}

/// A picture between processes.
#[derive(Deserialize, Serialize)]
pub struct Parcel {
    picture: u64,
    size: [u32; 2],
    /// The parts of its [`Look`], in their order.
    look: [bool; 3],
    memory: ParcelMemory,
    alive: Vec<u64>,
}

#[derive(Deserialize, Serialize)]
enum ParcelMemory {
    Known,
    Shared(SystemHandle, Opening),
    Copied(GenericSharedMemory, u32),
}

/// What it takes to open the memory, apart from its handle.
#[derive(Deserialize, Serialize)]
struct Opening {
    bytes: u64,
    dedicated: bool,
    device: [u8; 16],
    driver: [u8; 16],
}

impl Parcel {
    /// None if there is no more room for open files.
    pub fn pack(sent: Sent) -> Option<Self> {
        let memory = match sent.memory {
            Memory::Known => ParcelMemory::Known,
            Memory::Copied(Copied { bytes, pitch }) => ParcelMemory::Copied(
                GenericSharedMemory::from_bytes((*bytes).as_ref()),
                pitch,
            ),
            Memory::Shared(passport) => {
                let (handle, opening) = Opening::split(passport)?;
                ParcelMemory::Shared(handle, opening)
            },
        };
        let Look { blue_first, opaque, upright } = sent.look;
        let look = [blue_first, opaque, upright];
        Some(Self { picture: sent.picture, size: sent.size, look, memory, alive: sent.alive })
    }

    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    pub fn is_opaque(&self) -> bool {
        self.look[1]
    }

    pub fn unpack(self) -> Option<Sent> {
        struct Bytes(GenericSharedMemory);

        impl AsRef<[u8]> for Bytes {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        let memory = match self.memory {
            ParcelMemory::Known => Memory::Known,
            ParcelMemory::Copied(bytes, pitch) => {
                Memory::Copied(Copied { bytes: Box::new(Bytes(bytes)), pitch })
            },
            ParcelMemory::Shared(handle, opening) => Memory::Shared(opening.join(handle)?),
        };
        let [blue_first, opaque, upright] = self.look;
        let look = Look { blue_first, opaque, upright };
        Some(Sent { picture: self.picture, size: self.size, look, memory, alive: self.alive })
    }
}

#[cfg(not(target_os = "macos"))]
impl Opening {
    fn split(passport: sanderling_picture::Passport) -> Option<(SystemHandle, Self)> {
        let sanderling_picture::Passport { handle, bytes, dedicated, device, driver } = passport;
        let handle = SystemHandle::new(handle).ok()?;
        Some((handle, Self { bytes, dedicated, device, driver }))
    }

    fn join(self, handle: SystemHandle) -> Option<sanderling_picture::Passport> {
        let Self { bytes, dedicated, device, driver } = self;
        let handle = handle.take()?;
        Some(sanderling_picture::Passport { handle, bytes, dedicated, device, driver })
    }
}

#[cfg(target_os = "macos")]
#[expect(unsafe_code)]
impl Opening {
    fn split(passport: sanderling_picture::Passport) -> Option<(SystemHandle, Self)> {
        let nothing = Self { bytes: 0, dedicated: false, device: [0; 16], driver: [0; 16] };
        // SAFETY: the right to send belongs to whoever has the passport.
        Some((unsafe { SystemHandle::new(passport.port) }, nothing))
    }

    fn join(self, handle: SystemHandle) -> Option<sanderling_picture::Passport> {
        handle.take().map(|port| sanderling_picture::Passport { port })
    }
}

// The process with the driver.

/// Runs WebGL until the browser says that it is no longer needed, or is gone. `prepare` ran before.
pub fn serve(content: Content) {
    set_browsers_word(content.word);
    let news = content.news.clone();
    let before = content.shaders.map(|shaders| shaders.to_vec());
    sanderling_webgl::gpu::kept::start(before, move |shaders| {
        if shaders.len() <= MOST_SHADERS {
            let _ = news.send(News::Shaders(GenericSharedMemory::from_bytes(shaders)));
        }
    });
    let fronts = WebGLFronts::default();
    let pictures = Pictures::new(Painter::Elsewhere(content.news));
    let teller = pictures.teller();
    let known = fronts.clone();
    let replies = content.replies;
    let find = move |context| known.read().get(&context).cloned();
    let answering = thread::Builder::new().name("WebGLReplies".to_owned()).spawn(move || {
        while let Ok(answer) = replies.recv() {
            match answer {
                Answer::End => break,
                Answer::LetGo(context, picture) => {
                    if let Some(WebGLFront { pictures, .. }) = find(context) {
                        pictures.answer(Reply::LetGo(picture));
                    }
                },
                Answer::UseCopies(context) => {
                    let Some(WebGLFront { pictures, .. }) = find(context) else {
                        continue;
                    };
                    let again: Task = Box::new(move |painter| {
                        let sent = pictures.answer(Reply::UseCopies);
                        if let Some(parcel) = sent.and_then(Parcel::pack) {
                            painter.send(News::Picture(context, parcel));
                            painter.send(News::Again(context));
                        }
                    });
                    let _ = teller.send(again);
                },
            }
        }
        // Drivers do not always survive an orderly end.
        std::process::exit(0);
    });
    if let Err(error) = answering {
        error!("WebGL: no thread for replies: {error}");
        return;
    }
    WebGLThread::new(content.sender, content.messages, fronts, pictures).process();
}

/// Who gets the pictures.
pub(crate) enum Painter {
    Here(CrossProcessPaintApi),
    Elsewhere(GenericSender<News>),
}

impl Painter {
    /// Waits until the graphics card has drawn it.
    pub(crate) fn finish(&self, context: WebGLContextId, finishing: Finishing) {
        match self {
            Self::Here(_) => finishing.wait(),
            Self::Elsewhere(_) => {
                if let Some(parcel) = finishing.wait_and_pack().and_then(Parcel::pack) {
                    self.send(News::Picture(context, parcel));
                }
            },
        }
    }

    pub(crate) fn made(&self, context: WebGLContextId, alpha: bool) {
        self.send(News::Made { context, alpha });
    }

    pub(crate) fn removed(&self, context: WebGLContextId, key: Option<ImageKey>) {
        match (self, key) {
            (Self::Here(paint_api), Some(key)) => paint_api.delete_image(key),
            _ => self.send(News::Removed(context)),
        }
    }

    pub(crate) fn rest(&self, context: WebGLContextId, front: &Front) {
        if matches!(self, Self::Elsewhere(_)) {
            self.send(News::Alive(context, front.alive()));
        }
    }

    pub(crate) fn idle(&self, asked: u64) {
        self.send(News::Idle(asked));
    }

    /// The page shows the context as this image from now on, and not as the one before.
    pub(crate) fn add_image(
        &self,
        context: WebGLContextId,
        key: ImageKey,
        proof: u64,
        before: Option<ImageKey>,
        size: [i32; 2],
        alpha: bool,
    ) {
        let Self::Here(paint_api) = self else {
            return self.send(News::AddImage(context, key, proof, size));
        };
        if let Some(before) = before {
            paint_api.delete_image(before);
        }
        paint_api.add_image(key, image_descriptor(size, alpha), external_image_data(context), false);
    }

    pub(crate) fn update_image(
        &self,
        context: WebGLContextId,
        key: ImageKey,
        size: [i32; 2],
        alpha: bool,
        when: Shown,
    ) {
        let Self::Here(paint_api) = self else {
            return self.send(News::UpdateImage(context, size, when));
        };
        let descriptor = image_descriptor(size, alpha);
        when.update(paint_api, key, descriptor, external_image_data(context));
    }

    fn send(&self, news: News) {
        if let Self::Elsewhere(sender) = self {
            let _ = sender.send(news);
        }
    }
}

pub(crate) type Task = Box<dyn FnOnce(&Painter) + Send>;

/// Waits for pictures and tells the painter about them, in order, on a thread of its own, which
/// ends with this.
pub(crate) struct Pictures {
    tasks: Option<mpsc::Sender<Task>>,
    thread: Option<JoinHandle<()>>,
}

impl Pictures {
    pub(crate) fn new(painter: Painter) -> Self {
        let (tasks, receiver) = mpsc::channel::<Task>();
        let thread = thread::Builder::new()
            .name("WebGLPictures".to_owned())
            .spawn(move || {
                for task in receiver {
                    task(&painter);
                }
            })
            .expect("Thread spawning failed");
        Self { tasks: Some(tasks), thread: Some(thread) }
    }

    fn teller(&self) -> mpsc::Sender<Task> {
        self.tasks.clone().expect("only gone when this is dropped")
    }

    pub(crate) fn tell(&self, task: impl FnOnce(&Painter) + Send + 'static) {
        if let Some(tasks) = &self.tasks {
            let _ = tasks.send(Box::new(task));
        }
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.tasks = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// The browser.

/// Stands where the WebGL thread would be. Pages ask here for contexts.
pub(crate) struct Desk {
    pub start: Start,
    pub paint_api: CrossProcessPaintApi,
    pub ids: WebRenderExternalImageIdManager,
    pub fronts: WebGLFronts,
    pub(crate) state: Arc<Mutex<State>>,
}

#[derive(Default)]
pub(crate) struct State {
    helper: Option<Helper>,
    /// Counts processes.
    started: u64,
    crashes: u32,
}

struct Helper {
    number: u64,
    messages: Post<WebGLMsg>,
    replies: Post<Answer>,
    /// How many contexts it was asked for.
    asked: u64,
    process: Box<dyn Send>,
    follower: Option<JoinHandle<()>>,
}

/// Sends to the process, on a thread of its own, so that the painter never waits for it.
struct Post<T>(mpsc::SyncSender<T>);

impl<T> Clone for Post<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Serialize + Send + 'static> Post<T> {
    fn new(name: &str, process: GenericSender<T>) -> Option<Self> {
        let (sender, letters) = mpsc::sync_channel(MOST_WAITING);
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                // Until the process or everyone here is gone.
                for letter in letters {
                    if process.send(letter).is_err() {
                        break;
                    }
                }
            })
            .inspect_err(|error| error!("WebGL: no thread to send from: {error}"))
            .ok()?;
        Some(Self(sender))
    }

    /// Never waits. What does not fit is dropped, as nobody reads it.
    fn send(&self, letter: T) {
        if let Err(mpsc::TrySendError::Full(_)) = self.0.try_send(letter) {
            warn!("The process with WebGL does not listen");
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Desk {
    /// Until the browser ends. A page can send anything.
    pub(crate) fn run(self, messages: GenericReceiver<WebGLMsg>, may_exit: impl Fn() -> bool) {
        let messages = messages.route_preserving_errors();
        while let Ok(message) = messages.recv() {
            match message {
                Ok(message @ WebGLMsg::CreateContext(..)) => self.ask(message),
                Ok(message @ WebGLMsg::RemoveContextsOf(..)) => {
                    if let Some(helper) = &lock(&self.state).helper {
                        helper.messages.send(message);
                    }
                },
                Ok(WebGLMsg::Exit) if may_exit() => break,
                Ok(_) => {},
                Err(error) => warn!("Could not read a message for WebGL: {error:?}"),
            }
        }
        let helper = lock(&self.state).helper.take();
        if let Some(helper) = helper {
            helper.end();
        }
    }

    /// Without a process, the page hears that nobody is there, as the way to answer is dropped.
    fn ask(&self, message: WebGLMsg) {
        let mut state = lock(&self.state);
        if state.helper.is_none() {
            if state.crashes >= MOST_CRASHES {
                return;
            }
            state.started += 1;
            state.helper = self.start(state.started);
        }
        if let Some(helper) = &mut state.helper {
            helper.asked += 1;
            helper.messages.send(message);
        }
    }

    fn start(&self, number: u64) -> Option<Helper> {
        let (messages, messages_there) = generic_channel::channel()?;
        let (replies, replies_there) = generic_channel::channel()?;
        let (news_there, news) = generic_channel::channel()?;
        let shaders = Shaders::new();
        let process = (self.start)(Content {
            word: browsers_word(),
            shaders: shaders.read().map(|bytes| GenericSharedMemory::from_bytes(&bytes)),
            messages: messages_there,
            sender: messages.clone(),
            news: news_there,
            replies: replies_there,
        })?;
        let messages = Post::new("WebGLMessages", messages)?;
        let replies = Post::new("WebGLAnswers", replies)?;
        let follower = Follower {
            number,
            paint_api: self.paint_api.clone(),
            ids: self.ids.clone(),
            fronts: self.fronts.clone(),
            state: self.state.clone(),
            replies: replies.clone(),
            contexts: FxHashMap::default(),
            shaders,
        };
        let follower = thread::Builder::new()
            .name("WebGLNews".to_owned())
            .spawn(move || follower.run(news))
            .inspect_err(|error| error!("WebGL: no thread for news: {error}"))
            .ok()?;
        Some(Helper {
            number,
            messages,
            replies,
            asked: 0,
            process,
            follower: Some(follower),
        })
    }
}

impl Helper {
    /// Waits until the process and its pictures are gone.
    fn end(self) {
        self.replies.send(Answer::End);
        // This ends it, if it wants to or not. Only then the follower hears no more news.
        drop(self.process);
        if let Some(follower) = self.follower {
            let _ = follower.join();
        }
    }
}

/// The file with what the driver has made of shaders. It cannot have files of its own where it is,
/// and without them a game would wait for all of its shaders again after each start. The browser does
/// not look into the file: it comes from such a process, and only goes to the next one.
struct Shaders(Option<PathBuf>);

/// Large games need a few megabytes.
const MOST_SHADERS: usize = 32 << 20;

impl Shaders {
    fn new() -> Self {
        // Private windows leave nothing behind.
        let is_private = std::env::var_os("MESA_SHADER_CACHE_DISABLE").is_some();
        let folder = servo_config::opts::get().config_dir.clone().filter(|_| !is_private);
        Self(folder.map(|folder| folder.join("webgl-shaders")))
    }

    fn read(&self) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.0.as_ref()?).ok()?;
        // Most of a file that is almost full is for sites that are not visited any more.
        (!bytes.is_empty() && bytes.len() <= MOST_SHADERS / 4 * 3).then_some(bytes)
    }

    /// Never leaves half a file.
    fn keep(&self, bytes: &[u8]) {
        let Some(path) = self.0.as_ref().filter(|_| bytes.len() <= MOST_SHADERS) else {
            return;
        };
        let new = path.with_extension("new");
        let written = std::fs::write(&new, bytes).and_then(|()| std::fs::rename(&new, path));
        if let Err(error) = written {
            warn!("WebGL: could not keep shaders: {error}");
        }
    }
}

/// When the painter shows the new picture of a context.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) enum Shown {
    /// Together with what the page has changed in this frame, which waits for the picture.
    With(Epoch),
    /// Right away: a worker has drawn it, and its page may be busy or change nothing.
    Now,
    /// Whenever something is painted next.
    Later,
}

impl Shown {
    fn update(
        self,
        paint_api: &CrossProcessPaintApi,
        key: ImageKey,
        descriptor: ImageDescriptor,
        data: SerializableImageData,
    ) {
        let epoch = match self {
            Self::With(epoch) => Some(epoch),
            Self::Now | Self::Later => None,
        };
        let mut updates: SmallVec<[_; 1]> =
            smallvec![ImageUpdate::UpdateImage(key, descriptor, data, epoch)];
        if matches!(self, Self::Now) {
            updates.push(ImageUpdate::Redraw);
        }
        paint_api.update_images(key.into(), updates);
    }
}

/// What the browser knows of a context in the other process.
struct Followed {
    /// Its name for the painter.
    image: WebGLContextId,
    front: Front,
    alpha: bool,
    key: Option<ImageKey>,
    size: [i32; 2],
}

/// Hands the news of one process to the painter.
struct Follower {
    number: u64,
    paint_api: CrossProcessPaintApi,
    ids: WebRenderExternalImageIdManager,
    fronts: WebGLFronts,
    state: Arc<Mutex<State>>,
    replies: Post<Answer>,
    contexts: FxHashMap<WebGLContextId, Followed>,
    shaders: Shaders,
}

impl Follower {
    fn run(mut self, news: GenericReceiver<News>) {
        let news = news.route_preserving_errors();
        let mut has_ended = false;
        while let Ok(news) = news.recv() {
            match news {
                Ok(News::Idle(asked)) => has_ended |= self.end_if_idle(asked),
                Ok(News::Shaders(shaders)) => self.shaders.keep(&shaders),
                Ok(news) => self.handle(news),
                Err(error) => {
                    warn!("WebGL: could not read what its process says: {error:?}");
                },
            }
        }
        for context in self.contexts.keys().copied().collect::<Vec<_>>() {
            self.remove(context);
        }
        let mut state = lock(&self.state);
        let is_current =
            matches!(&state.helper, Some(helper) if helper.number == self.number);
        // Until now, whoever asked for a context asked the process that has ended. Names that it
        // has not used are for its contexts, and pages may wait for their first pictures.
        if is_current && !has_ended {
            for key in self.ids.take_unused_webgl_keys() {
                self.delete_image(key);
            }
        }
        // When the browser ends, its channels close first, and `Desk::run` ends the process.
        if is_current && !has_ended && !generic_channel::is_ending() {
            error!("The process with WebGL has ended on its own");
            state.crashes += 1;
            let helper = state.helper.take();
            // Waits for the process.
            drop(state);
            drop(helper);
        }
    }

    /// Whether the process has been told to end. It is still needed if a page has asked for another
    /// context meanwhile.
    fn end_if_idle(&self, asked: u64) -> bool {
        let mut state = lock(&self.state);
        let Some(helper) = state
            .helper
            .take_if(|helper| helper.number == self.number && helper.asked == asked)
        else {
            return false;
        };
        drop(state);
        helper.replies.send(Answer::End);
        true
    }

    fn handle(&mut self, news: News) {
        match news {
            News::Made { context, alpha } => {
                if self.contexts.len() >= MOST_CONTEXTS || self.contexts.contains_key(&context) {
                    return;
                }
                let replies = self.replies.clone();
                let front = Front::elsewhere(move |reply| {
                    let answer = match reply {
                        Reply::LetGo(picture) => Answer::LetGo(context, picture),
                        Reply::UseCopies => Answer::UseCopies(context),
                    };
                    replies.send(answer);
                });
                let image = WebGLContextId(self.ids.next_id(WebRenderImageHandlerType::WebGl).0);
                let pictures = front.clone();
                self.fronts.write().insert(image, WebGLFront { pictures, alpha });
                let followed = Followed { image, front, alpha, key: None, size: [1, 1] };
                self.contexts.insert(context, followed);
            },
            News::Removed(context) => self.remove(context),
            News::Picture(context, parcel) => {
                if let (Some(followed), Some(sent)) =
                    (self.contexts.get(&context), parcel.unpack())
                {
                    followed.front.receive(sent);
                }
            },
            News::Alive(context, alive) => {
                if let Some(followed) = self.contexts.get(&context) {
                    followed.front.keep_only(&alive);
                }
            },
            News::AddImage(context, key, proof, size) => {
                // It is one that a page has got for WebGL and given to this process, and nobody
                // uses it yet.
                let is_free = self.ids.take_webgl_key(&key, proof);
                let Some(followed) = self.contexts.get_mut(&context) else {
                    return;
                };
                if !is_free || !is_possible(size) {
                    return;
                }
                let before = followed.key.replace(key);
                followed.size = size;
                self.paint_api.add_image(
                    key,
                    image_descriptor(size, followed.alpha),
                    external_image_data(followed.image),
                    false,
                );
                if let Some(before) = before {
                    self.delete_image(before);
                }
            },
            News::UpdateImage(context, size, when) => {
                if let Some(followed) = self.contexts.get_mut(&context)
                    && is_possible(size)
                {
                    followed.size = size;
                    followed.update(&self.paint_api, when);
                }
            },
            News::Again(context) => {
                if let Some(followed) = self.contexts.get(&context) {
                    followed.update(&self.paint_api, Shown::Now);
                }
            },
            News::Idle(_) | News::Shaders(_) => {},
        }
    }

    fn remove(&mut self, context: WebGLContextId) {
        let Some(followed) = self.contexts.remove(&context) else {
            return;
        };
        self.fronts.write().remove(&followed.image);
        if let Some(key) = followed.key {
            self.delete_image(key);
        }
    }

    /// The painter must not wait for a picture of it, as it would show nothing new of any page.
    fn delete_image(&self, key: ImageKey) {
        self.ids.webgl_key_is_gone(key);
        self.paint_api.delete_image(key);
    }
}

impl Followed {
    fn update(&self, paint_api: &CrossProcessPaintApi, when: Shown) {
        if let Some(key) = self.key {
            let descriptor = image_descriptor(self.size, self.alpha);
            when.update(paint_api, key, descriptor, external_image_data(self.image));
        }
    }
}

fn is_possible(size: [i32; 2]) -> bool {
    size.iter().all(|side| (1..=32768).contains(side))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_waits_for_a_process_that_does_not_listen() {
        servo_config::opts::initialize_options(servo_config::opts::Opts {
            multiprocess: true,
            ..Default::default()
        });
        let (sender, _unread) = generic_channel::channel().unwrap();
        let post = Post::new("Test", sender).unwrap();
        let (done, is_done) = mpsc::channel();
        thread::spawn(move || {
            for picture in 0..100_000 {
                post.send(Answer::LetGo(WebGLContextId(1), picture));
            }
            done.send(()).unwrap();
        });
        is_done.recv_timeout(std::time::Duration::from_secs(20)).expect("it waited");
    }
}
