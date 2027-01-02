//! Opens devices for pages and sends on what comes from them. Everything here is on threads of its
//! own: opening can take seconds, and so can closing.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use embedder_traits::capture::{
    AudioWish, CaptureControl, CaptureError, CaptureKind, CaptureSettings, Captured, CapturedTrack,
    VideoWish,
};
use sanderling_capture::{
    Access, Camera, Device, Microphone, Permission, Picture, Problem, Screen, Sound, SourceKind,
    Wish, ask, now, permission,
};
use servo::CaptureRequest;
use servo_base::generic_channel::{self, GenericReceiver, GenericSender, GenericSharedMemory};
use servo_url::ImmutableOrigin;

use super::{Wake, echo, names, pictures, wishes};

/// How many pictures a page can have that it has not dealt with. More would only be late.
const MOST_AHEAD: usize = 3;
/// How many pieces of sound, of 10 ms each, wait for a page process that is busy.
const MOST_SOUND: usize = 50;
/// How long the first picture of a screen may take, which says how large it is.
const FIRST_PICTURE: Duration = Duration::from_secs(2);

/// Something that a page gets, once that is settled.
pub enum Plan {
    Camera(Device, VideoWish),
    Microphone(Device, AudioWish),
    /// By its id.
    Screen(String, VideoWish),
}

impl Plan {
    pub fn kind(&self) -> CaptureKind {
        match self {
            Self::Camera(..) => CaptureKind::Camera,
            Self::Microphone(..) => CaptureKind::Microphone,
            Self::Screen(..) => CaptureKind::Screen,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Opening,
    Running,
    /// What the system's settings forbid, if it was that.
    Over(Option<Access>),
}

/// What happens to a track, by its number among those of one request.
enum Event {
    /// The page, the browser or the user wants no more of it.
    Stop(usize),
    /// The device has stopped by itself.
    Ended(usize),
}

/// A device that a page has, or is about to get. It closes when this is dropped, which does not wait
/// for it.
pub struct Open {
    pub kind: CaptureKind,
    pub origin: ImmutableOrigin,
    /// Whether that is because the user always allows it on this site.
    pub is_stored: bool,
    stage: Arc<Mutex<Stage>>,
    index: usize,
    events: Sender<Event>,
}

impl Open {
    pub fn is_running(&self) -> bool {
        *lock(&self.stage) == Stage::Running
    }

    pub fn is_over(&self) -> bool {
        matches!(*lock(&self.stage), Stage::Over(_))
    }

    /// What the system does not let the browser use.
    pub fn denied(&self) -> Option<Access> {
        match *lock(&self.stage) {
            Stage::Over(denied) => denied,
            _ => None,
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Stop(self.index));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens everything that a page has asked for at once, or nothing. The page gets its answer when
/// all is open. `is_stored` says of a kind whether the user always allows it.
pub fn start(
    request: CaptureRequest,
    plans: Vec<Plan>,
    is_stored: impl Fn(CaptureKind) -> bool,
    wake: Wake,
) -> Vec<Open> {
    let (sender, events) = channel();
    let mut stages = Vec::new();
    let mut opens = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let stage = Arc::new(Mutex::new(Stage::Opening));
        stages.push(stage.clone());
        opens.push(Open {
            kind: plan.kind(),
            origin: request.origin.clone(),
            is_stored: is_stored(plan.kind()),
            stage,
            index,
            events: sender.clone(),
        });
    }
    let keeper = Keeper { stages, events, sender, wake };
    let thread = thread::Builder::new().name("Capture".into());
    // If there is no thread, the request goes, which refuses it.
    if thread.spawn(move || keeper.run(request, plans)).is_err() {
        opens.clear();
    }
    opens
}

/// Keeps the devices of one request open.
struct Keeper {
    stages: Vec<Arc<Mutex<Stage>>>,
    events: Receiver<Event>,
    sender: Sender<Event>,
    wake: Wake,
}

/// Whatever keeps a device open.
type Running = Box<dyn Send>;

impl Keeper {
    fn run(self, request: CaptureRequest, plans: Vec<Plan>) {
        let begin = now();
        let mut tracks = Vec::new();
        let mut running: Vec<Option<Running>> = Vec::new();
        let mut result = Ok(());
        for (index, plan) in plans.iter().enumerate() {
            match self.open(index, plan, &request.origin, begin) {
                Ok((track, device)) => {
                    tracks.push(track);
                    running.push(Some(device));
                }
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        // Much can have happened while the system asked the user.
        match self.events.try_recv() {
            Ok(Event::Stop(_)) => result = result.and(Err((CaptureError::NotAllowed, None))),
            Ok(Event::Ended(_)) => result = result.and(Err((CaptureError::NotReadable, None))),
            Err(_) => {}
        }
        if let Err((error, denied)) = result {
            // First, so that the page can try again right away.
            drop(running);
            self.set_all(Stage::Over(denied));
            request.answer(Err(error));
            (self.wake)();
            return;
        }
        self.set_all(Stage::Running);
        (self.wake)();
        if !request.answer(Ok(tracks)) {
            drop(running);
            self.set_all(Stage::Over(None));
            (self.wake)();
            return;
        }
        while running.iter().any(Option::is_some) {
            // `self` has a sender too, so this always comes back with something.
            let Ok(Event::Stop(index) | Event::Ended(index)) = self.events.recv() else {
                return;
            };
            if running[index].take().is_some() {
                *lock(&self.stages[index]) = Stage::Over(None);
                (self.wake)();
            }
        }
    }

    fn set_all(&self, stage: Stage) {
        for each in &self.stages {
            *lock(each) = stage;
        }
    }

    fn open(
        &self,
        index: usize,
        plan: &Plan,
        origin: &ImmutableOrigin,
        begin: Duration,
    ) -> Result<(CapturedTrack, Running), (CaptureError, Option<Access>)> {
        let access = match plan {
            Plan::Camera(..) => Access::Camera,
            Plan::Microphone(..) => Access::Microphone,
            Plan::Screen(..) => Access::Screen,
        };
        let failed = |problem| {
            if !matches!(problem, Problem::Denied) {
                eprintln!("sanderling: could not open a device for a page: {problem}");
            }
            match problem {
                Problem::NotFound => (CaptureError::NotFound, None),
                // For a screen, this mostly means that the user has cancelled the system's window.
                Problem::Denied if access == Access::Screen => (CaptureError::NotAllowed, None),
                Problem::Denied => (CaptureError::NotAllowed, Some(access)),
                Problem::Busy | Problem::Failed(_) => (CaptureError::NotReadable, None),
            }
        };
        if !may_use(access) {
            return Err((CaptureError::NotAllowed, Some(access)));
        }
        let channels = generic_channel::channel().zip(generic_channel::channel());
        let Some(((media_sender, media), (control, controls))) = channels else {
            return Err((CaptureError::NotReadable, None));
        };
        let line = Line::new(index, begin, media_sender, controls, self.sender.clone())
            .ok_or((CaptureError::NotReadable, None))?;
        let ended = Ending { index, events: self.sender.clone() };
        let on_end = move |problem: Problem| ended.tell(problem);
        let (settings, device): (_, Running) = match plan {
            Plan::Camera(device, wish) => {
                let wanted = wishes::camera(wish);
                let line = Arc::new(line);
                let other = line.clone();
                let on_picture = move |picture: &Arc<Picture>| other.picture(picture.clone());
                let view = View::open(&device.id, wanted, Box::new(on_picture), Box::new(on_end))
                    .map_err(failed)?;
                let lens = &view.lens;
                let (size, rate) = wishes::fit(wish, lens.size, lens.frame_rate)
                    .map_err(|error| (error, None))?;
                line.set_limits(size, lens.size, rate, lens.frame_rate);
                let (id, group) = names::ids(origin, device);
                let settings = CaptureSettings {
                    label: device.label.clone(),
                    device: id,
                    group,
                    width: size.0,
                    height: size.1,
                    frame_rate: rate,
                    ..Default::default()
                };
                (settings, Box::new(view))
            }
            Plan::Microphone(device, wish) => {
                let effects = wishes::effects(wish);
                // Before it, so that nothing of what is played is missing.
                let echo = effects.echo_cancellation.then(echo::Listening::new);
                let on_sound = move |sound: Sound| line.sound(sound);
                let microphone = Microphone::open(Some(&device.id), effects, on_sound, on_end)
                    .map_err(failed)?;
                let (id, group) = names::ids(origin, device);
                let settings = CaptureSettings {
                    label: device.label.clone(),
                    device: id,
                    group,
                    channels: microphone.channels().into(),
                    echo_cancellation: effects.echo_cancellation,
                    noise_suppression: effects.noise_suppression,
                    auto_gain: effects.auto_gain,
                    ..Default::default()
                };
                (settings, Box::new((microphone, echo)))
            }
            Plan::Screen(id, wish) => {
                let wanted = wishes::screen(wish);
                let (first, size) = sync_channel(1);
                let on_picture = move |picture: Picture| {
                    let _ = first.try_send((picture.width, picture.height));
                    line.picture(Arc::new(picture));
                };
                let screen =
                    Screen::open(id, wanted, true, on_picture, on_end).map_err(failed)?;
                let (width, height) = size.recv_timeout(FIRST_PICTURE).unwrap_or_default();
                let surface = match screen.kind() {
                    Some(SourceKind::Window) => "window",
                    _ => "monitor",
                };
                let settings = CaptureSettings {
                    // Not the title of a window, which can have more in it than the page may know.
                    label: if surface == "window" { "Window" } else { "Screen" }.into(),
                    device: names::source_id(origin, id),
                    width,
                    height,
                    frame_rate: wanted.frame_rate,
                    surface: Some(surface.into()),
                    ..Default::default()
                };
                (settings, Box::new(screen))
            }
        };
        let track = CapturedTrack { kind: plan.kind(), settings, media, control };
        Ok((track, device))
    }
}

/// Whether the system lets the browser use something. macOS may ask the user first.
pub fn may_use(access: Access) -> bool {
    match permission(access) {
        Permission::Granted => true,
        Permission::Denied => false,
        Permission::NotAsked => {
            let (sender, answer) = channel();
            ask(access, move |is_allowed| _ = sender.send(is_allowed));
            answer.recv().unwrap_or(false)
        }
    }
}

struct Ending {
    index: usize,
    events: Sender<Event>,
}

impl Ending {
    fn tell(&self, problem: Problem) {
        eprintln!("sanderling: a device of a page has stopped: {problem}");
        let _ = self.events.send(Event::Ended(self.index));
    }
}

/// Tells the keeper when a channel to the page has closed.
struct Hangup {
    index: usize,
    events: Sender<Event>,
}

impl Drop for Hangup {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Stop(self.index));
    }
}

enum Message {
    Picture(Arc<Picture>, Option<(u32, u32)>),
    Sound(Sound),
}

/// The way to a page. What a device gives is passed on by a thread, because a page process that
/// hangs would hold up the device, which then could not be closed.
struct Line {
    messages: SyncSender<Message>,
    /// How many pictures the page has not dealt with.
    ahead: Arc<AtomicUsize>,
    limits: Mutex<Limits>,
}

#[derive(Default)]
struct Limits {
    /// The size that the page gets, for pictures of the size that the camera has.
    size: Option<((u32, u32), (u32, u32))>,
    /// The time between two pictures, if the device gives too many.
    every: Option<Duration>,
    /// When the next one is due.
    next: Duration,
}

impl Limits {
    fn is_due(&mut self, time: Duration) -> bool {
        let Some(every) = self.every else {
            return true;
        };
        // Devices are not punctual.
        if time + every / 4 < self.next {
            return false;
        }
        // After a pause, those that were missing do not come all at once.
        self.next = (self.next + every).max(time + every / 2);
        true
    }
}

impl Line {
    fn new(
        index: usize,
        begin: Duration,
        media: GenericSender<Captured>,
        controls: GenericReceiver<CaptureControl>,
        events: Sender<Event>,
    ) -> Option<Self> {
        let ahead = Arc::new(AtomicUsize::new(0));
        let (messages, waiting) = sync_channel(MOST_SOUND);
        let (took, hangup) = (ahead.clone(), Hangup { index, events: events.clone() });
        let took = move |control| {
            let _ = &hangup;
            if let Ok(CaptureControl::Took) = control {
                let less = |ahead: usize| ahead.checked_sub(1);
                let _ = took.try_update(Ordering::AcqRel, Ordering::Acquire, less);
            }
        };
        if generic_channel::use_ipc() {
            controls.route_to(took);
        } else {
            let took = took;
            let thread = thread::Builder::new().name("Capture control".into());
            thread
                .spawn(move || {
                    while let Ok(control) = controls.recv() {
                        took(Ok(control));
                    }
                })
                .ok()?;
        }
        let hangup = Hangup { index, events };
        let thread = thread::Builder::new().name("Capture to page".into());
        thread
            .spawn(move || {
                let _hangup = hangup;
                // Ends when the device has closed, and the page hears it from the channel.
                for message in waiting {
                    if let Some(captured) = pack(message, begin)
                        && media.send(captured).is_err()
                    {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self { messages, ahead, limits: Mutex::default() })
    }

    /// The camera has pictures of the size `from`, and the page gets them in the size `to`.
    fn set_limits(&self, to: (u32, u32), from: (u32, u32), rate: f64, from_rate: f64) {
        let mut limits = lock(&self.limits);
        limits.size = (to != from).then_some((from, to));
        limits.every = (rate < from_rate - 0.5).then(|| Duration::from_secs_f64(1.0 / rate));
    }

    fn picture(&self, picture: Arc<Picture>) {
        let to = {
            let mut limits = lock(&self.limits);
            if self.ahead.load(Ordering::Acquire) >= MOST_AHEAD || !limits.is_due(picture.time) {
                return;
            }
            let has_size = |(from, _): &(_, _)| *from == (picture.width, picture.height);
            limits.size.filter(has_size).map(|(_, to)| to)
        };
        self.ahead.fetch_add(1, Ordering::AcqRel);
        if self.messages.try_send(Message::Picture(picture, to)).is_err() {
            self.ahead.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn sound(&self, sound: Sound) {
        let _ = self.messages.try_send(Message::Sound(sound));
    }
}

fn pack(message: Message, begin: Duration) -> Option<Captured> {
    let since = |time: Duration| time.saturating_sub(begin).as_micros() as i64;
    match message {
        Message::Picture(picture, to) => {
            let to = to.unwrap_or((picture.width, picture.height));
            let mut is_fine = false;
            let pixels = GenericSharedMemory::filled(pictures::size(to), |out| {
                is_fine = pictures::convert(&picture, to, out).is_some();
            });
            is_fine.then(|| Captured::Picture {
                time: since(picture.time),
                width: to.0,
                height: to.1,
                pixels,
            })
        }
        Message::Sound(sound) => Some(Captured::Sound {
            time: since(sound.time),
            samples: match sound.channels {
                1 => sound.data.iter().map(|value| [*value; 2]).collect(),
                _ => sound.data.as_chunks::<2>().0.to_vec(),
            },
        }),
    }
}

type OnPicture = Box<dyn FnMut(&Arc<Picture>) + Send>;
type OnEnd = Box<dyn FnOnce(Problem) + Send>;

struct Viewer {
    id: u64,
    on_picture: OnPicture,
    on_end: OnEnd,
}

/// An open camera, which several tracks can look through: most systems do not open one twice.
struct Lens {
    device: String,
    size: (u32, u32),
    frame_rate: f64,
    viewers: Arc<Mutex<Vec<Viewer>>>,
    is_over: Arc<AtomicBool>,
    _camera: Mutex<Camera>,
}

/// Also held while one opens or closes, so that nobody opens a camera that is about to close.
static LENSES: Mutex<Vec<Weak<Lens>>> = Mutex::new(Vec::new());

struct View {
    lens: ViewedLens,
    id: u64,
}

/// None only while it is dropped.
struct ViewedLens(Option<Arc<Lens>>);

impl std::ops::Deref for ViewedLens {
    type Target = Lens;

    fn deref(&self) -> &Lens {
        self.0.as_ref().expect("is there until it is dropped")
    }
}

impl View {
    fn open(
        device: &str,
        wish: Wish,
        on_picture: OnPicture,
        on_end: OnEnd,
    ) -> Result<Self, Problem> {
        static LAST: AtomicUsize = AtomicUsize::new(0);
        let id = LAST.fetch_add(1, Ordering::Relaxed) as u64;
        let viewer = Viewer { id, on_picture, on_end };
        let mut lenses = lock(&LENSES);
        lenses.retain(|lens| lens.strong_count() > 0);
        let known: Vec<_> = (lenses.iter().filter_map(Weak::upgrade))
            .filter(|lens| lens.device == device && !lens.is_over.load(Ordering::Acquire))
            .collect();
        let is_enough = |lens: &&Arc<Lens>| {
            lens.size.0 >= wish.width
                && lens.size.1 >= wish.height
                && lens.frame_rate >= wish.frame_rate - 0.5
        };
        let look = |lens: &Arc<Lens>, viewer| {
            lock(&lens.viewers).push(viewer);
            Self { lens: ViewedLens(Some(lens.clone())), id }
        };
        if let Some(lens) = known.iter().find(is_enough) {
            return Ok(look(lens, viewer));
        }
        let viewers = Arc::new(Mutex::new(Vec::<Viewer>::new()));
        let is_over = Arc::new(AtomicBool::new(false));
        let camera = Camera::open(
            Some(device),
            wish,
            {
                let viewers = viewers.clone();
                move |picture| {
                    let picture = Arc::new(picture);
                    for viewer in lock(&viewers).iter_mut() {
                        (viewer.on_picture)(&picture);
                    }
                }
            },
            {
                let (viewers, is_over) = (viewers.clone(), is_over.clone());
                move |problem: Problem| {
                    is_over.store(true, Ordering::Release);
                    // They stay in the list without this, until they are told to go.
                    for viewer in std::mem::take(&mut *lock(&viewers)) {
                        (viewer.on_end)(problem.clone());
                    }
                }
            },
        );
        let camera = match (camera, known.first()) {
            (Ok(camera), _) => camera,
            // Smaller than wished is better than nothing.
            (Err(_), Some(lens)) => return Ok(look(lens, viewer)),
            (Err(problem), None) => return Err(problem),
        };
        let lens = Arc::new(Lens {
            device: device.to_owned(),
            size: (camera.width(), camera.height()),
            frame_rate: camera.frame_rate(),
            viewers,
            is_over,
            _camera: Mutex::new(camera),
        });
        lenses.push(Arc::downgrade(&lens));
        lock(&lens.viewers).push(viewer);
        Ok(Self { lens: ViewedLens(Some(lens)), id })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // Waits for a picture that is on its way.
        lock(&self.lens.viewers).retain(|viewer| viewer.id != self.id);
        let _lenses = lock(&LENSES);
        self.lens.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fewer_pictures() {
        let count = |from: u32, to: f64| {
            let mut limits = Limits {
                every: Some(Duration::from_secs_f64(1.0 / to)),
                ..Default::default()
            };
            let times = (0..from * 10).map(|at| {
                // As uneven as cameras are.
                let late = f64::from(at * 7 % 5) / 1000.0;
                Duration::from_secs_f64(5.0 + f64::from(at) / f64::from(from) + late)
            });
            times.filter(|time| limits.is_due(*time)).count()
        };
        assert!((145..=155).contains(&count(30, 15.0)), "{}", count(30, 15.0));
        assert!((95..=105).contains(&count(30, 10.0)), "{}", count(30, 10.0));
        assert!((230..=250).contains(&count(30, 24.0)), "{}", count(30, 24.0));
        assert!((9..=12).contains(&count(30, 1.0)), "{}", count(30, 1.0));
    }
}
