//! From packets to a track.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sanderling_calls::{Encoded, Handle, Kind};
use servo_media::streams::MediaStreamType;

use super::buffer::{Buffer, BufferStats, PIECE};
use super::{Clock, codec, kind_of, lock};
use crate::format::{Codec, Micros, SECOND};
use crate::timer::Precise;
use crate::track::{Feed, Frame, LiveSound, StreamTrack};
use crate::{LiveAudio, LiveVideo};

/// Pictures that have not been decoded. More come only if the decoder is too slow.
const MOST_QUEUED: usize = 60;
const MOST_BYTES: usize = 8 << 20;
/// Decoded pictures that wait for their sound. They are large.
const MOST_HELD: usize = 30;
const LONGEST_HOLD: Duration = Duration::from_millis(600);
/// How often another key picture is asked for, if none comes.
const ASK_AGAIN: Duration = Duration::from_millis(1000);
/// How long nothing has to come for the thread to rest.
const REST: Duration = Duration::from_secs(3);

/// For `getStats()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Received {
    pub codec: Option<Codec>,
    pub frames: u64,
    pub key_frames: u64,
    pub decoded: u64,
    pub dropped: u64,
    pub decode_time: Duration,
    pub size: Option<(u32, u32)>,
    pub frames_per_second: f64,
    pub freezes: u32,
    pub freeze_time: Duration,
    pub key_frames_wanted: u64,
    pub sound: BufferStats,
    /// Between 0 and 1, of what was heard last.
    pub audio_level: f64,
    pub audio_energy: f64,
    pub audio_duration: f64,
    /// When the last packet came, and the level of sound that it names.
    pub last: Option<(Instant, u64, Option<i8>)>,
}

/// Decodes until it is dropped. The track ends then.
pub struct Receiver(Arc<Shared>);

pub(super) struct Shared {
    kind: Kind,
    handle: Handle,
    on_media: Box<dyn Fn() + Send + Sync>,
    start: Instant,
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    mid: Option<Arc<str>>,
    clock: Option<Arc<Clock>>,
    /// Whether the page knows that something comes.
    has_media: bool,
    is_over: bool,
    feed: Option<Feed>,
    is_running: bool,
    queue: VecDeque<(Instant, Encoded)>,
    bytes: usize,
    stats: Received,
}

impl Receiver {
    pub(super) fn new(
        kind: MediaStreamType,
        handle: Handle,
        on_media: Box<dyn Fn() + Send + Sync>,
    ) -> (Self, StreamTrack) {
        let shared = Arc::new(Shared {
            kind: kind_of(kind),
            handle,
            on_media,
            start: Instant::now(),
            state: Mutex::default(),
            news: Condvar::new(),
        });
        let weak = Arc::downgrade(&shared);
        let (track, feed) = StreamTrack::new(kind, move || {
            // Nobody wants it any more.
            if let Some(shared) = weak.upgrade() {
                shared.end();
            }
        });
        lock(&shared.state).feed = Some(feed);
        (Self(shared), track)
    }

    pub(super) fn shared(&self) -> &Arc<Shared> {
        &self.0
    }

    pub fn stats(&self) -> Received {
        lock(&self.0.state).stats.clone()
    }

    /// The track ends.
    pub fn end(&self) {
        self.0.end();
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Shared {
    pub(super) fn is(&self, mid: &str) -> bool {
        lock(&self.state).mid.as_deref() == Some(mid)
    }

    pub(super) fn set(&self, mid: Option<Arc<str>>, clock: Option<Arc<Clock>>) {
        let mut state = lock(&self.state);
        if state.mid != mid || mid.is_none() {
            state.has_media = false;
            state.queue.clear();
            state.bytes = 0;
        }
        state.mid = mid;
        state.clock = clock;
        self.news.notify_all();
    }

    fn end(&self) {
        let feed = {
            let mut state = lock(&self.state);
            state.is_over = true;
            state.queue.clear();
            state.feed.take()
        };
        self.news.notify_all();
        // Outside of the lock, because this ends the track, which may call `end` in turn.
        drop(feed);
    }

    /// Called on the thread of the calls.
    pub(super) fn take(self: &Arc<Self>, encoded: Encoded) {
        let now = Instant::now();
        if encoded.codec.kind() != self.kind || codec(encoded.codec).is_none() {
            return;
        }
        let mut state = lock(&self.state);
        if state.is_over {
            return;
        }
        let first = !std::mem::replace(&mut state.has_media, true);
        state.stats.last = Some((now, encoded.time, encoded.audio_level));
        state.stats.frames += 1;
        state.stats.key_frames += u64::from(encoded.key_frame);
        state.bytes += encoded.data.len();
        state.queue.push_back((now, encoded));
        if state.queue.len() > MOST_QUEUED && self.kind == Kind::Audio {
            // It has its own buffer. Nobody is taking anything.
            state.queue.pop_front();
        }
        if self.kind == Kind::Audio {
            state.bytes = 0;
        }
        if !std::mem::replace(&mut state.is_running, true) {
            let shared = self.clone();
            let started = thread::Builder::new().name("CallReceiver".into()).spawn(move || {
                match shared.kind {
                    Kind::Audio => shared.run_sound(),
                    Kind::Video => shared.run_pictures(),
                }
            });
            if let Err(error) = started {
                log::error!("A call cannot be decoded: {error}");
                state.is_running = false;
            }
        }
        drop(state);
        self.news.notify_all();
        if first {
            (self.on_media)();
        }
    }

    /// Hands something to the track, without holding on to the state while others look at it.
    fn feed(&self, give: impl FnOnce(&Feed)) {
        let feed = lock(&self.state).feed.take();
        let Some(feed) = feed else { return };
        give(&feed);
        let mut state = lock(&self.state);
        if !state.is_over {
            state.feed = Some(feed);
        }
        // Otherwise the track ends now.
    }

    fn run_sound(&self) {
        let _precise = Precise::new();
        let mut decoder = None;
        let mut buffer = Buffer::new();
        buffer.stats = lock(&self.state).stats.sound;
        let mut out = Vec::with_capacity(PIECE);
        let mut next = Instant::now();
        let mut samples = (self.start.elapsed().as_micros() * 48 / 1000) as u64;
        loop {
            let mut state = lock(&self.state);
            loop {
                if state.is_over {
                    return;
                }
                for (at, encoded) in std::mem::take(&mut state.queue) {
                    buffer.push(at, encoded.time, Bytes::from_owner(encoded.data), encoded.captured);
                }
                let now = Instant::now();
                let quiet = state.stats.last.is_none_or(|(at, ..)| now - at > REST);
                if quiet && buffer.is_empty() {
                    state.stats.audio_level = 0.0;
                    state.is_running = false;
                    return;
                }
                if now >= next {
                    break;
                }
                let wait = next - now;
                state = self.news.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
            let clock = state.clock.clone();
            drop(state);

            let now = Instant::now();
            // It was held up for long.
            if now > next + Duration::from_millis(200) {
                next = now;
            }
            next += Duration::from_millis(10);
            if decoder.is_none() {
                decoder = LiveAudio::new(2)
                    .map_err(|error| log::error!("The sound of a call cannot be decoded: {}", error.0))
                    .ok();
            }
            let Some(decoder) = &mut decoder else {
                let mut state = lock(&self.state);
                state.is_running = false;
                state.is_over = true;
                return;
            };
            buffer.extra = clock.as_ref().map_or(0, |clock| (clock.behind() * 48_000.0) as usize);
            buffer.pull(decoder, &mut out);
            if let (Some(clock), Some(moment)) = (&clock, buffer.moment()) {
                clock.plays(now, moment);
            }
            let level = super::send::level(&out);
            {
                let mut state = lock(&self.state);
                let stats = &mut state.stats;
                stats.sound = buffer.stats;
                stats.codec = Some(Codec::Opus);
                stats.audio_level = level;
                stats.audio_energy += level * level * 0.01;
                stats.audio_duration += 0.01;
            }
            let time = (samples * SECOND as u64 / 48_000) as Micros;
            samples += out.len() as u64;
            let sound = LiveSound { time, samples: std::mem::take(&mut out) };
            self.feed(|feed| feed.sound(sound));
        }
    }

    fn run_pictures(&self) {
        let _precise = Precise::new();
        let mut decoder: Option<(Codec, LiveVideo)> = None;
        let mut held: VecDeque<(Instant, Frame)> = VecDeque::new();
        let mut pictures = Vec::new();
        let mut needs_key = true;
        let mut asked: Option<Instant> = None;
        let mut rate = Rate::default();
        loop {
            // What is due goes first.
            let now = Instant::now();
            while held.front().is_some_and(|(due, _)| *due <= now) {
                let (_, frame) = held.pop_front().expect("looked at above");
                let size = match frame.rotation % 180 {
                    0 => (frame.picture.width, frame.picture.height),
                    _ => (frame.picture.height, frame.picture.width),
                };
                let froze = rate.count(now);
                let mut state = lock(&self.state);
                state.stats.size = Some(size);
                state.stats.frames_per_second = rate.per_second();
                if let Some(froze) = froze {
                    state.stats.freezes += 1;
                    state.stats.freeze_time += froze;
                }
                drop(state);
                self.feed(|feed| feed.picture(frame));
            }

            let mut state = lock(&self.state);
            let (encoded, clock) = loop {
                if state.is_over {
                    return;
                }
                if state.queue.len() > MOST_QUEUED || state.bytes > MOST_BYTES {
                    // The decoder is too slow. It goes on with the next key picture.
                    let last_key = state.queue.iter().rposition(|(_, encoded)| encoded.key_frame);
                    let count = last_key.unwrap_or(state.queue.len());
                    let gone: usize =
                        state.queue.drain(..count).map(|(_, encoded)| encoded.data.len()).sum();
                    state.bytes -= gone;
                    state.stats.dropped += count as u64;
                    needs_key = true;
                }
                if held.len() < MOST_HELD
                    && let Some((_, encoded)) = state.queue.pop_front()
                {
                    state.bytes -= encoded.data.len();
                    break (Some(encoded), state.clock.clone());
                }
                let now = Instant::now();
                let due = held.front().map(|(due, _)| due.saturating_duration_since(now));
                if due.is_some_and(|due| due.is_zero()) {
                    break (None, None);
                }
                if due.is_none() && state.stats.last.is_none_or(|(at, ..)| now - at > REST) {
                    state.stats.frames_per_second = 0.0;
                    // The decoder waits, as it may go on with a picture that builds on this one.
                    state = self.news.wait(state).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let wait = due.unwrap_or(REST);
                state = self.news.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
            };
            drop(state);
            let Some(encoded) = encoded else { continue };
            let Some(codec) = codec(encoded.codec) else { continue };
            let now = Instant::now();
            // What follows a gap builds on something that is not there.
            needs_key |= !encoded.contiguous && !encoded.key_frame;
            if encoded.key_frame {
                needs_key = false;
            }
            let ask = |asked: &mut Option<Instant>| {
                if asked.is_none_or(|at| now - at > ASK_AGAIN) {
                    *asked = Some(now);
                    lock(&self.state).stats.key_frames_wanted += 1;
                    self.handle.request_key_frame(encoded.mid.clone(), encoded.rid.clone());
                }
            };
            if needs_key {
                lock(&self.state).stats.dropped += 1;
                ask(&mut asked);
                continue;
            }
            if decoder.as_ref().is_none_or(|(known, _)| *known != codec) {
                decoder = None;
                match LiveVideo::new(codec, false) {
                    Ok(new) => decoder = Some((codec, new)),
                    Err(error) => log::error!("The video of a call cannot be decoded: {}", error.0),
                }
            }
            let Some((_, video)) = &mut decoder else {
                lock(&self.state).stats.dropped += 1;
                needs_key = true;
                continue;
            };
            let pts = (encoded.time as i128 * SECOND as i128 / 90_000) as Micros;
            pictures.clear();
            let data = Bytes::from_owner(encoded.data.clone());
            let result = video.decode(&data, pts, &mut pictures);
            let took = now.elapsed();
            {
                let mut state = lock(&self.state);
                state.stats.codec = Some(codec);
                state.stats.decode_time += took;
                match &result {
                    Ok(()) => state.stats.decoded += 1,
                    Err(_) => state.stats.dropped += 1,
                }
            }
            if let Err(error) = result {
                log::debug!("A picture of a call could not be decoded: {}", error.0);
                needs_key = true;
                ask(&mut asked);
                continue;
            }
            let now = Instant::now();
            let until = clock.zip(encoded.captured);
            let until = until.and_then(|(clock, made)| clock.until(now, made.as_secs_f64()));
            let wait = Duration::try_from_secs_f64(until.unwrap_or(0.0)).unwrap_or_default();
            // Never before one that came earlier.
            let due = (now + wait.min(LONGEST_HOLD)).max(held.back().map_or(now, |(due, _)| *due));
            for picture in pictures.drain(..) {
                held.push_back((due, Frame { picture, rotation: encoded.rotation }));
            }
        }
    }
}

/// How many pictures there are in a second.
#[derive(Default)]
struct Rate {
    shown: VecDeque<Instant>,
}

impl Rate {
    /// Returns how long it stood still if that was too long.
    fn count(&mut self, now: Instant) -> Option<Duration> {
        let since = self.shown.back().map(|last| now - *last);
        let usual = match (self.shown.front(), self.shown.back()) {
            (Some(first), Some(last)) if self.shown.len() > 4 => {
                Some((*last - *first) / (self.shown.len() as u32 - 1))
            },
            _ => None,
        };
        self.shown.push_back(now);
        while self.shown.len() > 5 && now - self.shown[0] > Duration::from_secs(1) {
            self.shown.pop_front();
        }
        let (since, usual) = since.zip(usual)?;
        // As the specification of the statistics defines a freeze.
        (since > (usual * 3).max(usual + Duration::from_millis(150))).then_some(since)
    }

    fn per_second(&self) -> f64 {
        let (Some(first), Some(last)) = (self.shown.front(), self.shown.back()) else { return 0.0 };
        let time = (*last - *first).as_secs_f64();
        if time > 0.0 { (self.shown.len() - 1) as f64 / time } else { 0.0 }
    }
}
