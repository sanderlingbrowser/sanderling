//! What a `MediaStreamTrack` stands for: pictures or sound that come as they are made, from a
//! camera, a screen, a call, a canvas or an `AudioContext`. All of it stays in the page process.
//!
//! Who makes them has a [`Feed`]. Each [`StreamTrack`] of it can be switched off and stopped by
//! itself, and whoever wants to show, send or record it is a [`Listener`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use servo_base::generic_channel::GenericSharedMemory;
use servo_media::player::video::planes_to_bgra;
use servo_media::streams::{MediaStreamId, MediaStreamType};

use crate::decode::{Picture, picture_size};
use crate::format::Micros;

/// A picture on its way.
pub struct Frame {
    pub picture: Picture,
    /// How far it has to be turned clockwise to stand upright: 0, 90, 180 or 270.
    pub rotation: u16,
}

impl Frame {
    /// As it is shown.
    pub fn size(&self) -> (u32, u32) {
        let Picture { width, height, .. } = self.picture;
        if self.rotation % 180 == 0 { (width, height) } else { (height, width) }
    }

    /// The two planes of the picture when it stands upright.
    pub fn upright(&self) -> GenericSharedMemory {
        if self.rotation % 360 == 0 {
            return self.picture.pixels.clone();
        }
        let (width, height) = (self.picture.width as usize, self.picture.height as usize);
        let (brightness, colors) = self.picture.pixels.split_at(width * height);
        let mut pixels = Vec::with_capacity(self.picture.pixels.len());
        turn(brightness.as_chunks::<1>().0, width, height, self.rotation, &mut pixels);
        let half = (width.div_ceil(2), height.div_ceil(2));
        turn(colors.as_chunks::<2>().0, half.0, half.1, self.rotation, &mut pixels);
        GenericSharedMemory::from_bytes(&pixels)
    }

    /// The upright picture as blue, green, red and 255 for each pixel.
    pub fn to_bgra(&self) -> Vec<u8> {
        let (width, height) = self.size();
        let area = width as usize * height as usize;
        planes_to_bgra(width as usize, &self.upright(), area, self.picture.color)
    }
}

/// Appends a plane after turning it clockwise.
fn turn<const N: usize>(
    plane: &[[u8; N]],
    width: usize,
    height: usize,
    rotation: u16,
    out: &mut Vec<u8>,
) {
    let mut add = |x: usize, y: usize| out.extend_from_slice(&plane[y * width + x]);
    match rotation % 360 {
        90 => (0..width).for_each(|x| (0..height).rev().for_each(|y| add(x, y))),
        180 => (0..height).rev().for_each(|y| (0..width).rev().for_each(|x| add(x, y))),
        270 => (0..width).rev().for_each(|x| (0..height).for_each(|y| add(x, y))),
        _ => (0..height).for_each(|y| (0..width).for_each(|x| add(x, y))),
    }
}

/// Sound at 48 kHz, in pieces of any length up to 120 ms, usually 10.
pub struct LiveSound {
    pub time: Micros,
    pub samples: Vec<[f32; 2]>,
}

#[derive(Clone)]
pub enum Live {
    Picture(Arc<Frame>),
    Sound(Arc<LiveSound>),
    /// The source is gone, or the track was stopped. Nothing follows.
    Ended,
}

/// What the page says that a track shows, or what is known about it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Hint {
    #[default]
    None,
    Motion,
    /// Text, for example of a screen: it must stay sharp.
    Detail,
    Speech,
    Music,
}

type Hear = Box<dyn FnMut(Live) + Send>;

/// Hears a track until it is dropped. After that, it is not called again, so it must not be
/// dropped from within its own call.
#[must_use]
pub struct Listener {
    ear: Arc<Ear>,
    track: Weak<Inner>,
}

struct Ear(Mutex<Option<Hear>>);

impl Ear {
    fn hear(&self, live: Live) {
        let is_end = matches!(live, Live::Ended);
        let mut hear = lock(&self.0);
        if let Some(hear) = &mut *hear {
            hear(live);
        }
        if is_end {
            *hear = None;
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        *lock(&self.ear.0) = None;
        if let Some(track) = self.track.upgrade() {
            lock(&track.ears).retain(|ear| !Arc::ptr_eq(ear, &self.ear));
        }
    }
}

/// What is behind one or several tracks.
struct Source {
    tracks: Mutex<Vec<Weak<Inner>>>,
    ended: AtomicBool,
    /// Called once, when nobody has a track any more that is not stopped.
    on_unused: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Called each time when somebody begins to look or listen, and nobody did.
    on_heard: Mutex<Option<Box<dyn Fn() + Send>>>,
}

struct Inner {
    id: MediaStreamId,
    kind: MediaStreamType,
    source: Arc<Source>,
    enabled: AtomicBool,
    hint: Mutex<Hint>,
    stopped: AtomicBool,
    ears: Mutex<Vec<Arc<Ear>>>,
    /// Called if the source ends it, and not if the page stops it.
    on_ended: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// For those who start to listen when nothing moves.
    last: Mutex<Option<Arc<Frame>>>,
}

/// A track, for the object of the page and for whoever uses it. Clones are the same track.
#[derive(Clone)]
pub struct StreamTrack(Arc<Inner>);

/// Where pictures or sound go in. The tracks end when it is dropped.
pub struct Feed(Arc<Source>);

static TRACKS: LazyLock<Mutex<HashMap<MediaStreamId, Weak<Inner>>>> = LazyLock::new(Default::default);

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl StreamTrack {
    /// `on_unused` is called when the last track of this source was stopped or dropped, on any
    /// thread. A camera is switched off then.
    pub fn new(
        kind: MediaStreamType,
        on_unused: impl FnOnce() + Send + 'static,
    ) -> (Self, Feed) {
        let source = Arc::new(Source {
            tracks: Mutex::default(),
            ended: AtomicBool::new(false),
            on_unused: Mutex::new(Some(Box::new(on_unused))),
            on_heard: Mutex::default(),
        });
        (Self::of(kind, source.clone()), Feed(source))
    }

    fn of(kind: MediaStreamType, source: Arc<Source>) -> Self {
        let ended = source.ended.load(Ordering::Acquire);
        let inner = Arc::new(Inner {
            id: MediaStreamId::new(),
            kind,
            source,
            enabled: AtomicBool::new(true),
            hint: Mutex::default(),
            stopped: AtomicBool::new(ended),
            ears: Mutex::default(),
            on_ended: Mutex::default(),
            last: Mutex::default(),
        });
        lock(&inner.source.tracks).push(Arc::downgrade(&inner));
        lock(&TRACKS).insert(inner.id, Arc::downgrade(&inner));
        Self(inner)
    }

    /// The one with this id, if somebody still has it.
    pub fn find(id: &MediaStreamId) -> Option<Self> {
        lock(&TRACKS).get(id)?.upgrade().map(Self)
    }

    /// As `clone()` of a page: from the same source, but switched off and stopped by itself.
    pub fn another(&self) -> Self {
        let other = Self::of(self.0.kind, self.0.source.clone());
        other.set_enabled(self.is_enabled());
        other.set_hint(self.hint());
        *lock(&other.0.last) = lock(&self.0.last).clone();
        if self.has_ended() {
            other.stop();
        }
        other
    }

    pub fn id(&self) -> MediaStreamId {
        self.0.id
    }

    pub fn kind(&self) -> MediaStreamType {
        self.0.kind
    }

    pub fn is_enabled(&self) -> bool {
        self.0.enabled.load(Ordering::Relaxed)
    }

    /// While it is off, it gives black pictures and silence.
    pub fn set_enabled(&self, enabled: bool) {
        self.0.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn hint(&self) -> Hint {
        *lock(&self.0.hint)
    }

    /// Encoders look at it with each picture.
    pub fn set_hint(&self, hint: Hint) {
        *lock(&self.0.hint) = hint;
    }

    /// Of the last picture, as it is shown.
    pub fn size(&self) -> Option<(u32, u32)> {
        lock(&self.0.last).as_ref().map(|frame| frame.size())
    }

    pub fn has_ended(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        *lock(&self.0.on_ended) = None;
        self.0.stop();
    }

    /// Calls `on_ended` once if the source ends, on any thread, but not after [`Self::stop`].
    pub fn on_ended(&self, on_ended: impl FnOnce() + Send + 'static) {
        *lock(&self.0.on_ended) = Some(Box::new(on_ended));
    }

    /// Calls `hear` on the thread of the source, which it must not hold up. A picture that is
    /// there already comes at once, and so does the end.
    pub fn listen(&self, hear: impl FnMut(Live) + Send + 'static) -> Listener {
        let ear = Arc::new(Ear(Mutex::new(Some(Box::new(hear)))));
        let was_heard = self.0.source.is_heard();
        lock(&self.0.ears).push(ear.clone());
        let last = lock(&self.0.last).clone();
        if self.has_ended() {
            ear.hear(Live::Ended);
        } else if let Some(frame) = last {
            ear.hear(Live::Picture(self.0.shown(&frame)));
        }
        if !was_heard && let Some(on_heard) = &*lock(&self.0.source.on_heard) {
            on_heard();
        }
        Listener { ear, track: Arc::downgrade(&self.0) }
    }
}

impl Inner {
    fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        *lock(&self.last) = None;
        for ear in std::mem::take(&mut *lock(&self.ears)) {
            ear.hear(Live::Ended);
        }
        self.source.look();
    }

    fn shown(&self, frame: &Arc<Frame>) -> Arc<Frame> {
        match self.enabled.load(Ordering::Relaxed) {
            true => frame.clone(),
            false => Arc::new(black(&frame.picture)),
        }
    }

    fn tell(&self, live: &Live) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let live = match live {
            Live::Picture(frame) => {
                *lock(&self.last) = Some(frame.clone());
                if lock(&self.ears).is_empty() {
                    return;
                }
                Live::Picture(self.shown(frame))
            },
            Live::Sound(sound) if !self.enabled.load(Ordering::Relaxed) => {
                let samples = vec![[0.0; 2]; sound.samples.len()];
                Live::Sound(Arc::new(LiveSound { time: sound.time, samples }))
            },
            live => live.clone(),
        };
        let ears = lock(&self.ears).clone();
        for ear in ears {
            ear.hear(live.clone());
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        lock(&TRACKS).remove(&self.id);
        self.stopped.store(true, Ordering::Release);
        self.source.look();
    }
}

impl Source {
    fn tracks(&self) -> Vec<Arc<Inner>> {
        let mut tracks = lock(&self.tracks);
        tracks.retain(|track| track.strong_count() > 0);
        tracks.iter().filter_map(Weak::upgrade).collect()
    }

    fn is_heard(&self) -> bool {
        self.tracks().iter().any(|track| !lock(&track.ears).is_empty())
    }

    /// Whether anybody still wants it.
    fn look(&self) {
        if self.tracks().iter().all(|track| track.stopped.load(Ordering::Acquire)) {
            let on_unused = lock(&self.on_unused).take();
            if let Some(on_unused) = on_unused {
                on_unused();
            }
        }
    }
}

impl Feed {
    pub fn picture(&self, frame: Frame) {
        let live = Live::Picture(Arc::new(frame));
        self.0.tracks().iter().for_each(|track| track.tell(&live));
    }

    pub fn sound(&self, sound: LiveSound) {
        let live = Live::Sound(Arc::new(sound));
        self.0.tracks().iter().for_each(|track| track.tell(&live));
    }

    /// Whether anybody looks or listens. If not, nothing has to be decoded or read.
    pub fn is_heard(&self) -> bool {
        self.0.is_heard()
    }

    /// Calls `on_heard` each time when [`Self::is_heard`] becomes true, on any thread. It must not
    /// give pictures or sound from within this call.
    pub fn on_heard(&self, on_heard: impl Fn() + Send + 'static) {
        *lock(&self.0.on_heard) = Some(Box::new(on_heard));
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
        for track in self.0.tracks() {
            let on_ended = lock(&track.on_ended).take();
            track.stop();
            if let Some(on_ended) = on_ended {
                on_ended();
            }
        }
    }
}

/// What a `MediaStream` consists of, for those who play or record all of it.
#[derive(Clone, Default)]
pub struct Tracks(Arc<TracksInner>);

#[derive(Default)]
struct TracksInner {
    tracks: Mutex<Vec<StreamTrack>>,
    watchers: Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>,
}

impl Tracks {
    pub fn get(&self) -> Vec<StreamTrack> {
        lock(&self.0.tracks).clone()
    }

    pub fn set(&self, tracks: Vec<StreamTrack>) {
        *lock(&self.0.tracks) = tracks;
        let watchers: Vec<_> = {
            let mut watchers = lock(&self.0.watchers);
            watchers.retain(|watcher| watcher.strong_count() > 0);
            watchers.iter().filter_map(Weak::upgrade).collect()
        };
        watchers.iter().for_each(|watcher| watcher());
    }

    /// `changed` is called, as long as it exists, when tracks came or went.
    pub fn watch(&self, changed: &Arc<dyn Fn() + Send + Sync>) {
        lock(&self.0.watchers).push(Arc::downgrade(changed));
    }
}

fn black(picture: &Picture) -> Frame {
    let (width, height) = (picture.width, picture.height);
    let brightness = width as usize * height as usize;
    let mut pixels = vec![128; picture_size(width, height)];
    pixels[..brightness].fill(16);
    Frame {
        picture: Picture {
            pts: picture.pts,
            width,
            height,
            pixels: GenericSharedMemory::from_bytes(&pixels),
            alpha: None,
            color: picture.color,
        },
        rotation: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::channel;

    use super::*;

    fn frame(brightness: u8) -> Frame {
        Frame {
            picture: Picture {
                pts: 0,
                width: 2,
                height: 2,
                pixels: GenericSharedMemory::from_bytes(&[brightness; 6]),
                alpha: None,
                color: Default::default(),
            },
            rotation: 0,
        }
    }

    #[test]
    fn copies_stop_by_themselves() {
        let unused = Arc::new(AtomicUsize::new(0));
        let count = unused.clone();
        let (one, feed) = StreamTrack::new(MediaStreamType::Video, move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let two = one.another();
        assert!(!feed.is_heard());
        feed.picture(frame(99));

        // Who comes late still gets the picture that is there.
        let (sender, heard) = channel();
        let listener = two.listen(move |live| {
            let _ = sender.send(match live {
                Live::Picture(frame) => i32::from(frame.picture.pixels[0]),
                Live::Sound(_) => -2,
                Live::Ended => -1,
            });
        });
        assert!(feed.is_heard());
        one.stop();
        two.set_enabled(false);
        feed.picture(frame(99));
        two.set_enabled(true);
        feed.picture(frame(98));
        assert_eq!(unused.load(Ordering::Relaxed), 0);
        assert!(StreamTrack::find(&two.id()).is_some());
        two.stop();
        two.stop();
        feed.picture(frame(97));
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), [99, 16, 98, -1]);
        assert_eq!(unused.load(Ordering::Relaxed), 1);
        drop(listener);

        let id = two.id();
        drop(two);
        assert!(StreamTrack::find(&id).is_none());
        assert_eq!(unused.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn turns_pictures() {
        // Three wide and two high, with two pairs of colours.
        let turned = |rotation| {
            let pixels = GenericSharedMemory::from_bytes(&[1, 2, 3, 4, 5, 6, 10, 11, 20, 21]);
            let picture = Picture::new(0, 3, 2, pixels, Default::default()).unwrap();
            let frame = Frame { picture, rotation };
            (frame.size(), frame.upright().to_vec())
        };
        assert_eq!(turned(0), ((3, 2), vec![1, 2, 3, 4, 5, 6, 10, 11, 20, 21]));
        assert_eq!(turned(90), ((2, 3), vec![4, 1, 5, 2, 6, 3, 10, 11, 20, 21]));
        assert_eq!(turned(180), ((3, 2), vec![6, 5, 4, 3, 2, 1, 20, 21, 10, 11]));
        assert_eq!(turned(270), ((2, 3), vec![3, 6, 2, 5, 1, 4, 20, 21, 10, 11]));
    }

    #[test]
    fn says_when_somebody_listens() {
        let (track, feed) = StreamTrack::new(MediaStreamType::Audio, || {});
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        feed.on_heard(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let one = track.listen(|_| {});
        let two = track.listen(|_| {});
        assert_eq!(count.load(Ordering::Relaxed), 1);
        drop((one, two));
        assert!(!feed.is_heard());
        let _three = track.listen(|_| {});
        assert_eq!(count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn ends_with_its_source() {
        let (track, feed) = StreamTrack::new(MediaStreamType::Audio, || {});
        let (sender, heard) = channel();
        let _listener = track.listen(move |live| {
            let _ = sender.send(matches!(live, Live::Ended));
        });
        feed.sound(LiveSound { time: 0, samples: vec![[0.5; 2]; 480] });
        drop(feed);
        assert!(track.has_ended() && track.another().has_ended());
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), [false, true]);
    }
}
