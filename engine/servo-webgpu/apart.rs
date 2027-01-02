/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: WebGPU in a process of its own for each site, which has the driver of the graphics
//! card.
//!
//! WebGPU gives pages far more of the driver than WebGL does: programs that compute, and memory that
//! they can lay out. So a site that takes over this process must find nothing there that belongs to
//! another one. The process starts when the site asks for WebGPU, and ends with the site's pages.
//! Pages send their commands there without the browser.
//!
//! The browser only gets finished pictures, if possible as memory of the graphics card. Nothing that
//! comes from there is trusted: that process can only change images that a page gave to one of its
//! canvases.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use euclid::default::Size2D;
use log::{debug, error, warn};
use paint_api::{
    CrossProcessPaintApi, ImageUpdate, SerializableImageData, WebRenderExternalImageIdManager,
    WebRenderImageHandlerType,
};
use rustc_hash::FxHashMap;
use sanderling_picture::{Front, Reply};
use serde::{Deserialize, Serialize};
use servo_base::Epoch;
use servo_base::generic_channel::{self, GenericReceiver, GenericSender, GenericSharedMemory};
use servo_canvas_traits::webgl::WebGLContextId;
use smallvec::smallvec;
use webgl::apart::Parcel;
use webgl::webgl_thread::{WebGLFront, external_image_data, image_descriptor};
pub use webgl::webgl_thread::WebGLFronts;
use webgpu_traits::{Requests, WebGPU, WebGPUContextId, WebGPUMsg, WebGPURequest};
use webrender_api::{ImageDescriptor, ImageDescriptorFlags, ImageFormat, ImageKey};

use crate::canvas::MOST_PIXELS_A_SIDE;
use crate::wgpu_thread::WGPU;

/// How often a process with pages can start it again. They get no more WebGPU after that. Others do,
/// as a page can bring its own one down.
const MOST_RESTARTS: u32 = 20;

/// How long a process may take to end by itself.
const LAST_WORK: Duration = Duration::from_secs(1);

/// More canvases than a page has.
const MOST_CANVASES: usize = 4096;

/// Starts the process. Whoever drops the result ends it.
pub type Start = fn(Content) -> Option<Box<dyn Send>>;

/// All that the process gets.
#[derive(Deserialize, Serialize)]
pub struct Content {
    requests: GenericReceiver<Vec<WebGPURequest>>,
    /// Where pages send their commands: to the process itself.
    sender: WebGPU,
    script: GenericSender<WebGPUMsg>,
    news: GenericSender<News>,
    answers: GenericReceiver<Answer>,
    /// Closed when the process has to end, whatever it is doing.
    life: GenericReceiver<()>,
}

/// What the browser hears.
#[derive(Deserialize, Serialize)]
pub(crate) enum News {
    Made(WebGPUContextId),
    Removed(WebGPUContextId),
    /// The same for a canvas whose last picture stays, until the page deletes its image.
    Over(WebGPUContextId),
    AddImage(WebGPUContextId, ImageKey, u64),
    /// The page waits for this if it has an epoch. Otherwise the window has to be drawn again for it.
    Show { context: WebGPUContextId, shown: Shown, epoch: Option<Epoch> },
}

/// What a canvas shows now.
#[derive(Deserialize, Serialize)]
pub(crate) enum Shown {
    /// It is empty.
    Nothing,
    /// The same as before.
    Before,
    /// A picture in memory of the graphics card.
    Shared(Parcel),
    Pixels(Picture),
}

/// What the browser says about shared pictures.
#[derive(Deserialize, Serialize)]
pub(crate) enum Answer {
    LetGo(WebGPUContextId, u64),
    UseCopies(WebGPUContextId),
}

/// What a page has drawn. Rows follow each other without gaps.
#[derive(Deserialize, Serialize)]
pub(crate) struct Picture {
    pub pixels: GenericSharedMemory,
    pub size: Size2D<u32>,
    pub format: ImageFormat,
    pub is_opaque: bool,
}

// The process with the driver.

/// Ends this process. Drivers do not always survive an orderly end, and can stand still in it, so
/// they do not hear of it where the system allows that.
fn end() -> ! {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            safe fn _exit(status: i32) -> !;
        }
        _exit(0)
    }
    #[cfg(not(unix))]
    std::process::exit(0)
}

/// Runs WebGPU until the browser says that it is no longer needed, or is gone.
pub fn serve(content: Content) {
    let life = content.life;
    let waiting = thread::Builder::new().name("WebGPULife".to_owned()).spawn(move || {
        let _ = life.recv();
        end();
    });
    if let Err(error) = waiting {
        error!("WebGPU: no thread to wait for the end: {error}");
        return;
    }
    WGPU::new(content.requests, content.sender, content.script, content.news, content.answers)
        .run();
    end();
}

// The browser.

/// WebGPU for the pages of one script thread. It ends when this is dropped.
pub struct Site {
    webgpu: WebGPU,
    state: Arc<State>,
    restarts: u32,
    /// What the browser itself wants from there.
    wishes: mpsc::Sender<WebGPURequest>,
    process: Arc<Process>,
    _life: GenericSender<()>,
}

/// None if there is none, or if it has ended.
struct Process(Mutex<Option<Box<dyn Send>>>);

impl Process {
    fn end(&self) {
        let process = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(process);
    }
}

/// Lets a thread of its own send what the browser says to the other side. A page can keep that side
/// so busy that it takes in nothing more, and neither the browser nor its painters may wait for it.
fn send_apart<T: Send + 'static>(
    name: &str,
    send: impl Fn(T) -> bool + Send + 'static,
) -> Option<mpsc::Sender<T>> {
    let (sender, messages) = mpsc::channel();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            // Sending fails when the process ends, also while it waits.
            while let Ok(message) = messages.recv() &&
                send(message)
            {}
        })
        .inspect_err(|error| error!("WebGPU: no thread: {error}"))
        .ok()?;
    Some(sender)
}

#[derive(Default)]
struct State {
    has_ended: AtomicBool,
    is_unwanted: AtomicBool,
}

impl Site {
    /// Also returns what the script thread hears from there. Without `start`, it is a thread of this
    /// process. `before` is the one that has crashed.
    pub fn start(
        start: Option<Start>,
        paint_api: CrossProcessPaintApi,
        ids: WebRenderExternalImageIdManager,
        fronts: WebGLFronts,
        before: Option<&Self>,
    ) -> Option<(Self, GenericReceiver<WebGPUMsg>)> {
        let restarts = before.map_or(0, |before| before.restarts + 1);
        if restarts > MOST_RESTARTS {
            return None;
        }
        let (sender, requests) = generic_channel::channel()?;
        let (script, script_there) = generic_channel::channel()?;
        let (news, news_here) = generic_channel::channel()?;
        let (answers, answers_there) = generic_channel::channel()?;
        let (life, life_there) = generic_channel::channel()?;
        let webgpu = WebGPU(Requests::new(sender));
        let content = Content {
            requests,
            sender: webgpu.clone(),
            script,
            news,
            answers: answers_there,
            life: life_there,
        };
        let process = match start {
            Some(start) => Some(start(content)?),
            None => {
                let Content { requests, sender, script, news, answers, life } = content;
                thread::Builder::new()
                    .name("WGPU".to_owned())
                    .spawn(move || {
                        let _life = life;
                        WGPU::new(requests, sender, script, news, answers).run();
                    })
                    .inspect_err(|error| error!("WebGPU: no thread: {error}"))
                    .ok()?;
                None
            },
        };
        let process = Arc::new(Process(Mutex::new(process)));
        let ending = process.clone();
        let state = Arc::new(State::default());
        let wishes_there = webgpu.clone();
        let wishes = send_apart("WebGPUWishes", move |wish| wishes_there.0.send(wish).is_ok())?;
        let follower = Follower {
            paint_api,
            ids,
            fronts,
            answers: send_apart("WebGPUAnswers", move |answer| answers.send(answer).is_ok())?,
            canvases: FxHashMap::default(),
            state: state.clone(),
        };
        thread::Builder::new()
            .name("WebGPUNews".to_owned())
            .spawn(move || {
                follower.run(news_here);
                ending.end();
            })
            .inspect_err(|error| error!("WebGPU: no thread for news: {error}"))
            .ok()?;
        Some((Self { webgpu, state, restarts, wishes, process, _life: life }, script_there))
    }

    /// Where pages send their commands. None if nobody is there any more.
    pub fn channel(&self) -> Option<WebGPU> {
        (!self.state.has_ended.load(Ordering::Acquire)).then(|| self.webgpu.clone())
    }

    /// Sends a request from the browser, and does not wait.
    pub fn send(&self, request: WebGPURequest) {
        let _ = self.wishes.send(request);
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.state.is_unwanted.store(true, Ordering::Release);
        self.send(WebGPURequest::Exit);
        // It can stand still in the driver, or belong to a page that has taken it over.
        let process = self.process.clone();
        let end = move || {
            thread::sleep(LAST_WORK);
            process.end();
        };
        if let Err(error) = thread::Builder::new().name("WebGPUEnd".to_owned()).spawn(end) {
            error!("WebGPU: no thread for the end of its process: {error}");
            self.process.end();
        }
    }
}

/// What the browser knows of a canvas.
#[derive(Default)]
struct Followed {
    /// The image that it is shown as.
    key: Option<ImageKey>,
    /// The shared pictures, and their name for the painters.
    shared: Option<(WebGLContextId, Front)>,
    last: Last,
    /// Nobody draws any more. The image belongs to a canvas element of the page.
    is_over: bool,
}

/// What a canvas shows.
#[derive(Default)]
enum Last {
    #[default]
    Nothing,
    Shared(ImageDescriptor),
    Pixels(ImageDescriptor, GenericSharedMemory),
}

/// Hands the pictures of one site to the painter.
struct Follower {
    paint_api: CrossProcessPaintApi,
    ids: WebRenderExternalImageIdManager,
    /// Where the painters find shared pictures.
    fronts: WebGLFronts,
    answers: mpsc::Sender<Answer>,
    canvases: FxHashMap<WebGPUContextId, Followed>,
    state: Arc<State>,
}

impl Follower {
    fn run(mut self, news: GenericReceiver<News>) {
        let news = news.route_preserving_errors();
        while let Ok(news) = news.recv() {
            match news {
                Ok(news) => self.handle(news),
                Err(error) => warn!("WebGPU: could not read what its process says: {error:?}"),
            }
        }
        self.state.has_ended.store(true, Ordering::Release);
        for context in self.canvases.keys().copied().collect::<Vec<_>>() {
            self.remove(context);
        }
        // When the browser ends, its channels close first.
        if !self.state.is_unwanted.load(Ordering::Acquire) && !generic_channel::is_ending() {
            error!("The process with WebGPU has ended on its own");
        }
    }

    fn handle(&mut self, news: News) {
        match news {
            News::Made(context) => {
                self.forget_deleted();
                if self.canvases.len() < MOST_CANVASES {
                    self.canvases.entry(context).or_default();
                }
            },
            News::Removed(context) => self.remove(context),
            News::Over(context) => {
                if let Some(canvas) = self.canvases.get_mut(&context) {
                    canvas.is_over = true;
                }
                self.forget_deleted();
            },
            News::AddImage(context, key, proof) => {
                // It is one that a page has got for this, and nobody uses it yet.
                let is_free = self.ids.take_webgl_key(&key, proof);
                let Some(canvas) = self.canvases.get_mut(&context).filter(|_| is_free) else {
                    return;
                };
                let before = canvas.key.replace(key);
                let (descriptor, data) = canvas.image();
                self.paint_api.add_image(key, descriptor, data, false);
                if let Some(before) = before {
                    self.delete_image(before);
                }
            },
            News::Show { context, shown, epoch } => {
                if !self.canvases.contains_key(&context) {
                    return;
                }
                // For tests: a fault of sharing only shows as more work.
                match &shown {
                    Shown::Shared(_) => debug!("A picture in memory of the card"),
                    Shown::Pixels(_) => debug!("A picture in main memory"),
                    Shown::Nothing | Shown::Before => {},
                }
                let last = match shown {
                    Shown::Nothing => Some(Last::Nothing),
                    Shown::Before => None,
                    Shown::Shared(parcel) => self.receive(context, parcel),
                    Shown::Pixels(picture) => Some(
                        picture
                            .check()
                            .map_or(Last::Nothing, |(descriptor, data)| Last::Pixels(descriptor, data)),
                    ),
                };
                let Some(canvas) = self.canvases.get_mut(&context) else {
                    return;
                };
                if let Some(last) = last {
                    canvas.last = last;
                }
                if let Some(key) = canvas.key {
                    let (descriptor, data) = canvas.image();
                    let mut updates = smallvec![ImageUpdate::UpdateImage(key, descriptor, data, epoch)];
                    if epoch.is_none() {
                        updates.push(ImageUpdate::Redraw);
                    }
                    self.paint_api.update_images(key.into(), updates);
                }
            },
        }
    }

    /// The painters get it when they look for the newest picture of the canvas.
    fn receive(&mut self, context: WebGPUContextId, parcel: Parcel) -> Option<Last> {
        let size = parcel.size();
        if size.iter().any(|side| !(1..=MOST_PIXELS_A_SIDE).contains(side)) {
            warn!("WebGPU: a picture cannot be that large");
            return None;
        }
        let descriptor = image_descriptor(size.map(|side| side as i32), !parcel.is_opaque());
        let sent = parcel.unpack()?;
        let canvas = self.canvases.get_mut(&context)?;
        let (_, front) = canvas.shared.get_or_insert_with(|| {
            let answers = self.answers.clone();
            let front = Front::elsewhere(move |reply| {
                let answer = match reply {
                    Reply::LetGo(picture) => Answer::LetGo(context, picture),
                    Reply::UseCopies => Answer::UseCopies(context),
                };
                let _ = answers.send(answer);
            });
            let image = WebGLContextId(self.ids.next_id(WebRenderImageHandlerType::WebGl).0);
            let pictures = front.clone();
            self.fronts.write().insert(image, WebGLFront { pictures, alpha: true });
            (image, front)
        });
        front.receive(sent);
        Some(Last::Shared(descriptor))
    }

    /// Lets go of the last pictures that no page shows any more.
    fn forget_deleted(&mut self) {
        let deleted = self.canvases.iter().filter(|(_, canvas)| {
            canvas.is_over && canvas.key.is_none_or(|key| !self.ids.is_webgpu_key(&key))
        });
        // A picture may have come after the page had deleted the image, so that is deleted again.
        for context in deleted.map(|(context, _)| *context).collect::<Vec<_>>() {
            self.remove(context);
        }
    }

    fn remove(&mut self, context: WebGPUContextId) {
        let Some(canvas) = self.canvases.remove(&context) else {
            return;
        };
        if let Some((image, _)) = canvas.shared {
            self.fronts.write().remove(&image);
        }
        if let Some(key) = canvas.key {
            self.delete_image(key);
        }
    }

    /// No painter may wait for a picture of it any more, also not for a page that says so only now.
    fn delete_image(&self, key: ImageKey) {
        self.ids.webgl_key_is_gone(key);
        self.paint_api.delete_image(key);
    }
}

impl Followed {
    fn image(&self) -> (ImageDescriptor, SerializableImageData) {
        match (&self.last, &self.shared) {
            (Last::Shared(descriptor), Some((image, _))) => {
                (*descriptor, external_image_data(*image))
            },
            (Last::Pixels(descriptor, pixels), _) => {
                (*descriptor, SerializableImageData::Raw(pixels.clone()))
            },
            _ => nothing(),
        }
    }
}

/// One pixel that cannot be seen.
fn nothing() -> (ImageDescriptor, SerializableImageData) {
    let descriptor = ImageDescriptor {
        format: ImageFormat::BGRA8,
        size: Size2D::new(1, 1).cast_unit(),
        stride: None,
        offset: 0,
        flags: ImageDescriptorFlags::empty(),
    };
    (descriptor, SerializableImageData::Raw(GenericSharedMemory::from_bytes(&[0; 4])))
}

impl Picture {
    /// None if it cannot be what it says that it is.
    fn check(self) -> Option<(ImageDescriptor, GenericSharedMemory)> {
        let Self { pixels, size, format, is_opaque } = self;
        let sides = 1..=MOST_PIXELS_A_SIDE;
        let is_possible = sides.contains(&size.width) &&
            sides.contains(&size.height) &&
            matches!(format, ImageFormat::BGRA8 | ImageFormat::RGBA8) &&
            u64::from(size.width) * u64::from(size.height) * 4 == pixels.len() as u64;
        if !is_possible {
            warn!("WebGPU: a picture is not as large as it says");
            return None;
        }
        let descriptor = ImageDescriptor {
            format,
            size: size.cast().cast_unit(),
            stride: None,
            offset: 0,
            flags: if is_opaque {
                ImageDescriptorFlags::IS_OPAQUE
            } else {
                ImageDescriptorFlags::empty()
            },
        };
        Some((descriptor, pixels))
    }
}
