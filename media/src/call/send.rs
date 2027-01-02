//! From a track to packets.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_calls::{CodecName, Encoded, Encoding, Handle, Kind, Sending};

use super::{CallMedia, codec, lock};
use crate::encode::{
    AudioEncoder, AudioSettings, EncodedPicture, Layout, PACKET, RawPicture, VideoEncoder,
    VideoSettings, audio_encoder, can_encode, video_encoder,
};
use crate::format::{Codec, Micros};
use crate::track::{Frame, Hint, Listener, Live, StreamTrack};

/// Sound that was not encoded yet. More means that the encoder does not get on.
const MOST_SOUND: usize = 48_000 / 5;
/// A picture that stands still is sent again after this, for those who have lost something, and
/// because it gets sharper.
const STILL: Duration = Duration::from_secs(1);
/// How long a new size has to do before another one is tried.
const SETTLE: Duration = Duration::from_secs(4);
const SOUND_BITRATE: u32 = 32_000;
const MUSIC_BITRATE: u32 = 96_000;
const MOST_FRAME_RATE: f64 = 60.0;

/// What one encoder has done, for `getStats()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sent {
    pub rid: Option<Arc<str>>,
    pub codec: Option<Codec>,
    pub active: bool,
    pub frames: u64,
    pub key_frames: u64,
    pub bytes: u64,
    pub encode_time: Duration,
    pub size: Option<(u32, u32)>,
    pub frames_per_second: f64,
    pub target_bitrate: u32,
    pub key_frames_wanted: u64,
    /// "none", "bandwidth" or "cpu".
    pub limited_by: &'static str,
    pub size_changes: u32,
}

/// What the track gives, for `getStats()`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Source {
    pub size: Option<(u32, u32)>,
    pub frames: u64,
    pub frames_per_second: f64,
    /// Between 0 and 1.
    pub audio_level: f64,
    pub audio_energy: f64,
    pub audio_duration: f64,
}

/// Encodes a track as long as the other side takes it. It ends when it is dropped.
pub struct Sender {
    shared: Arc<Shared>,
    track: Mutex<Option<StreamTrack>>,
    /// Never dropped while the state is locked: that waits for a call of it to end.
    listener: Mutex<Option<Listener>>,
}

pub(super) struct Shared {
    pub kind: Kind,
    pub handle: Handle,
    media: CallMedia,
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    plan: Option<Arc<Plan>>,
    is_over: bool,
    is_running: bool,
    /// The last picture, and whether it was encoded.
    frame: Option<(Instant, Arc<Frame>)>,
    is_new: bool,
    arrived: VecDeque<Instant>,
    sound: VecDeque<[f32; 2]>,
    /// When the last sound came.
    sound_at: Option<Instant>,
    keys: Vec<Option<Arc<str>>>,
    /// In bits per second, for all encodings.
    given: u32,
    wanted: u64,
    /// Of 100 packets.
    loss: u32,
    hint: Hint,
    sent: Vec<Sent>,
    source: Source,
}

/// What was agreed.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    sending: Sending,
    encodings: Vec<Encoding>,
}

/// How loud sound is, between 0 and 1.
pub(super) fn level(samples: &[[f32; 2]]) -> f64 {
    let power: f64 = samples.iter().flatten().map(|sample| f64::from(*sample).powi(2)).sum();
    (power / (samples.len().max(1) * 2) as f64).sqrt().min(1.0)
}

/// As packets say it, from 0 for the loudest to -127.
fn decibels(level: f64) -> i8 {
    (20.0 * level.max(1e-7).log10()).round().clamp(-127.0, 0.0) as i8
}

/// How many bits a video of this size is good with.
fn good_bitrate((width, height): (u32, u32), frame_rate: f64, sharp: bool) -> f64 {
    let pixels = f64::from(width) * f64::from(height);
    // Larger pictures have less in each pixel, and faster ones less that is new.
    let rate = (frame_rate.clamp(1.0, 60.0) / 30.0).powf(0.7);
    let good = 2_500_000.0 * (pixels / 921_600.0).powf(0.8) * rate;
    if sharp { good.max(1_000_000.0) } else { good }
}

impl Sender {
    pub(super) fn new(kind: Kind, handle: Handle, media: CallMedia) -> Self {
        let shared = Shared {
            kind,
            handle,
            media,
            state: Mutex::default(),
            news: Condvar::new(),
        };
        Self { shared: Arc::new(shared), track: Mutex::default(), listener: Mutex::default() }
    }

    pub(super) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Also for `replaceTrack()`: the numbers of the packets go on.
    pub fn set_track(&self, track: Option<StreamTrack>) {
        let mut ours = lock(&self.track);
        let same = match (&*ours, &track) {
            (Some(old), Some(new)) => old.id() == new.id(),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        *ours = track;
        drop(ours);
        *lock(&self.listener) = None;
        {
            let mut state = lock(&self.shared.state);
            state.frame = None;
            state.is_new = false;
            state.sound.clear();
            state.arrived.clear();
        }
        self.listen();
    }

    /// After each negotiation and each change of parameters. Without `sending`, the other side
    /// takes nothing.
    pub fn set(&self, sending: Option<Sending>, encodings: &[Encoding]) {
        let plan = sending.map(|sending| Plan { sending, encodings: encodings.to_vec() });
        {
            let mut state = lock(&self.shared.state);
            if state.plan.as_deref() == plan.as_ref() {
                return;
            }
            state.plan = plan.map(Arc::new);
            if state.plan.is_none() {
                state.wanted = 0;
            }
        }
        self.shared.news.notify_all();
        self.listen();
        self.shared.media.share();
    }

    /// Hears the track while there is somebody to send it to.
    fn listen(&self) {
        let is_wanted = {
            let mut state = lock(&self.shared.state);
            let is_wanted = !state.is_over
                && (state.plan.as_ref())
                    .is_some_and(|plan| plan.encodings.iter().any(|encoding| encoding.active));
            if is_wanted && !std::mem::replace(&mut state.is_running, true) {
                let shared = self.shared.clone();
                let started = thread::Builder::new().name("CallSender".into()).spawn(move || {
                    match shared.kind {
                        Kind::Audio => shared.run_sound(),
                        Kind::Video => shared.run_pictures(),
                    }
                });
                if let Err(error) = started {
                    log::error!("A call cannot be encoded: {error}");
                    state.is_running = false;
                }
            }
            is_wanted
        };
        let mut listener = lock(&self.listener);
        if !is_wanted {
            *listener = None;
        } else if listener.is_none()
            && let Some(track) = &*lock(&self.track)
        {
            let shared = Arc::downgrade(&self.shared);
            let hint = track.clone();
            *listener = Some(track.listen(move |live| {
                if let Some(shared) = shared.upgrade() {
                    shared.hear(live, &hint);
                }
            }));
        }
    }

    pub fn stats(&self) -> (Source, Vec<Sent>) {
        let state = lock(&self.shared.state);
        let mut source = state.source;
        let now = Instant::now();
        let recent = state.arrived.iter().filter(|at| now - **at < Duration::from_secs(1));
        source.frames_per_second = recent.count() as f64;
        (source, state.sent.clone())
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        lock(&self.shared.state).is_over = true;
        self.shared.news.notify_all();
        *lock(&self.listener) = None;
    }
}

impl Shared {
    pub(super) fn is(&self, mid: &str) -> bool {
        lock(&self.state).plan.as_ref().is_some_and(|plan| &*plan.sending.mid == mid)
    }

    pub(super) fn want_key(&self, rid: Option<Arc<str>>) {
        let mut state = lock(&self.state);
        if state.keys.len() < 16 && !state.keys.contains(&rid) {
            state.keys.push(rid);
        }
        drop(state);
        self.news.notify_all();
    }

    pub(super) fn wanted(&self) -> u64 {
        lock(&self.state).wanted
    }

    pub(super) fn give(&self, bitrate: u64) {
        lock(&self.state).given = bitrate.min(u32::MAX.into()) as u32;
    }

    fn want(&self, wanted: u64) {
        let is_news = {
            let mut state = lock(&self.state);
            let is_news = wanted.abs_diff(state.wanted) * 20 > state.wanted;
            if is_news {
                state.wanted = wanted;
            }
            is_news
        };
        if is_news {
            self.media.share();
        }
    }

    /// Called on the thread of the source.
    fn hear(&self, live: Live, track: &StreamTrack) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        state.hint = track.hint();
        match live {
            Live::Picture(frame) if self.kind == Kind::Video => {
                let (width, height) = (frame.picture.width, frame.picture.height);
                state.source.size = Some(match frame.rotation % 180 {
                    0 => (width, height),
                    _ => (height, width),
                });
                state.source.frames += 1;
                state.arrived.push_back(now);
                while state.arrived.len() > 120
                    || state.arrived.front().is_some_and(|at| now - *at > Duration::from_secs(2))
                {
                    state.arrived.pop_front();
                }
                state.frame = Some((now, frame));
                state.is_new = true;
            },
            Live::Sound(sound) if self.kind == Kind::Audio => {
                let level = level(&sound.samples);
                let time = sound.samples.len() as f64 / 48_000.0;
                state.source.audio_level = level;
                state.source.audio_energy += level * level * time;
                state.source.audio_duration += time;
                state.sound.extend(&sound.samples);
                let too_much = state.sound.len().saturating_sub(MOST_SOUND);
                state.sound.drain(..too_much);
                state.sound_at = Some(now);
            },
            _ => return,
        }
        drop(state);
        self.news.notify_all();
    }

    fn run_sound(self: &Arc<Self>) {
        let start = Instant::now();
        let mut encoder: Option<(AudioSettings, Box<dyn AudioEncoder>)> = None;
        // The time of the next packet, in samples.
        let mut time = 0u64;
        let mut count = 0u64;
        let mut samples = Vec::with_capacity(PACKET * 2);
        loop {
            let (plan, given, loss, hint, late) = {
                let mut state = lock(&self.state);
                loop {
                    if state.is_over {
                        return;
                    }
                    if state.sound.len() >= PACKET && state.plan.is_some() {
                        break;
                    }
                    if state.plan.is_none() {
                        state.sound.clear();
                    }
                    state = self.news.wait(state).unwrap_or_else(|error| error.into_inner());
                }
                samples.clear();
                // When the first of them was made.
                let since = state.sound_at.map_or(Duration::ZERO, |at| at - start);
                let late = (since.as_micros() * 48 / 1000) as u64;
                let late = late.saturating_sub(state.sound.len() as u64);
                samples.extend(state.sound.drain(..PACKET));
                let plan = state.plan.clone().expect("looked at above");
                (plan, state.given, state.loss, state.hint, late)
            };
            // After a pause it goes on where the clock is. Otherwise it goes by the samples, as the
            // clock of the device is not quite ours.
            if late > time + 4800 {
                time = late;
            }
            let at = time;
            time += PACKET as u64;
            let encoding = plan.encodings.first().filter(|encoding| encoding.active);
            let known = plan.sending.codecs.iter().find(|known| known.codec.name == CodecName::Opus);
            let (Some(encoding), Some(known)) = (encoding, known) else { continue };

            let parameter = |name: &str| parameter(&known.codec.parameters, name);
            let is_music = hint == Hint::Music;
            let channels = if parameter("stereo") == Some("1") || parameter("sprop-stereo") == Some("1") { 2 } else { 1 };
            let mut most = if is_music { MUSIC_BITRATE * channels / 2 } else { SOUND_BITRATE * channels };
            if let Some(average) = parameter("maxaveragebitrate").and_then(|rate| rate.parse().ok()) {
                most = average;
            }
            if let Some(limit) = encoding.max_bitrate {
                most = most.min(limit);
            }
            let most = most.clamp(6_000, 510_000);
            self.want(most.into());
            let mut settings = AudioSettings {
                channels,
                bitrate: if given > 0 { most.min(given.max(12_000)) } else { most },
                speech: !is_music,
                fec: parameter("useinbandfec") == Some("1"),
                loss,
                dtx: parameter("usedtx") == Some("1"),
            };
            if let Some((old, _)) = &encoder {
                // Small changes are not worth it.
                if old.bitrate.abs_diff(settings.bitrate) * 10 < old.bitrate {
                    settings.bitrate = old.bitrate;
                }
                if (old.channels, old.speech) != (settings.channels, settings.speech) {
                    encoder = None;
                }
            }
            if encoder.is_none() {
                match audio_encoder(&settings) {
                    Ok(new) => encoder = Some((settings, new)),
                    Err(error) => {
                        log::error!("Sound cannot be encoded: {}", error.0);
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    },
                }
            }
            let Some((old, opus)) = &mut encoder else { continue };
            if *old != settings {
                *old = settings;
                if let Err(error) = opus.set(&settings) {
                    log::error!("Sound cannot be encoded: {}", error.0);
                    encoder = None;
                    continue;
                }
            }
            let input: Vec<f32> = match channels {
                1 => samples.iter().map(|[left, right]| (left + right) / 2.0).collect(),
                _ => samples.iter().flatten().copied().collect(),
            };
            let before = Instant::now();
            let data = match opus.encode(&input) {
                Ok(data) => data,
                Err(error) => {
                    log::error!("Sound cannot be encoded: {}", error.0);
                    encoder = None;
                    continue;
                },
            };
            {
                let mut state = lock(&self.state);
                if state.sent.len() != 1 {
                    state.sent = vec![Sent { limited_by: "none", ..Sent::default() }];
                }
                let sent = &mut state.sent[0];
                sent.codec = Some(Codec::Opus);
                sent.active = true;
                sent.encode_time += before.elapsed();
                sent.target_bitrate = settings.bitrate;
                if let Some(data) = &data {
                    sent.frames += 1;
                    sent.bytes += data.len() as u64;
                }
            }
            if let Some(data) = data {
                self.handle.write(Encoded {
                    mid: plan.sending.mid.clone(),
                    rid: None,
                    codec: CodecName::Opus,
                    payload: known.payload,
                    time: at,
                    key_frame: false,
                    contiguous: true,
                    captured: None,
                    audio_level: Some(decibels(level(&samples))),
                    rotation: 0,
                    data: data.to_vec().into(),
                });
            }
            count += 1;
            // The encoder repeats more when more is lost.
            if count.is_multiple_of(150) {
                let shared = Arc::downgrade(self);
                let mid = plan.sending.mid.clone();
                self.handle.stats(move |stats| {
                    let ours = stats.outgoing.iter().find(|stream| stream.mid == mid);
                    if let (Some(shared), Some(loss)) =
                        (shared.upgrade(), ours.and_then(|stream| stream.loss))
                    {
                        lock(&shared.state).loss = (loss.clamp(0.0, 1.0) * 100.0) as u32;
                    }
                });
            }
        }
    }

    fn run_pictures(&self) {
        let start = Instant::now();
        let mut layers: Vec<Layer> = Vec::new();
        let mut last_plan: Option<Arc<Plan>> = None;
        // Those codecs that did not work.
        let mut broken: Vec<CodecName> = Vec::new();
        loop {
            let (plan, frame, came, keys, given, hint, rate) = {
                let mut state = lock(&self.state);
                loop {
                    if state.is_over {
                        return;
                    }
                    if state.plan.is_none() {
                        // Encoders take much memory.
                        layers.clear();
                        last_plan = None;
                        state.keys.clear();
                        state = self.news.wait(state).unwrap_or_else(|error| error.into_inner());
                        continue;
                    }
                    let Some((at, _)) = &state.frame else {
                        state = self.news.wait(state).unwrap_or_else(|error| error.into_inner());
                        continue;
                    };
                    let still = at.max(&layers.iter().filter_map(|l| l.last).max().unwrap_or(*at)).elapsed();
                    if state.is_new || !state.keys.is_empty() || still >= STILL {
                        break;
                    }
                    let wait = STILL - still;
                    state = self.news.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
                }
                let is_new = std::mem::take(&mut state.is_new);
                let (at, frame) = state.frame.clone().expect("looked at above");
                let came = if is_new { at } else { Instant::now() };
                let arrived = &state.arrived;
                let rate = match (arrived.front(), arrived.back()) {
                    (Some(first), Some(last)) if arrived.len() > 5 && last > first => {
                        (arrived.len() - 1) as f64 / (*last - *first).as_secs_f64()
                    },
                    _ => 30.0,
                };
                let keys = std::mem::take(&mut state.keys);
                let plan = state.plan.clone().expect("looked at above");
                (plan, frame, came, keys, state.given, state.hint, rate)
            };
            let known = plan.sending.codecs.iter().find(|known| {
                let name = known.codec.name;
                !broken.contains(&name) && codec(name).is_some_and(can_encode)
            });
            let Some(known) = known else {
                thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Some(kind) = codec(known.codec.name) else { continue };
            if !last_plan.as_ref().is_some_and(|last| Arc::ptr_eq(last, &plan)) {
                update_layers(&mut layers, &plan, kind);
                last_plan = Some(plan.clone());
            }

            let picture = &frame.picture;
            let raw = RawPicture {
                pts: came.saturating_duration_since(start).as_micros() as Micros,
                width: picture.width,
                height: picture.height,
                layout: Layout::Nv12,
                pixels: picture.pixels.clone(),
            };
            let size = (picture.width, picture.height);
            let sharp = matches!(hint, Hint::Detail);
            for layer in &mut layers {
                layer.frame_rate = rate.min(layer.encoding.max_framerate.unwrap_or(MOST_FRAME_RATE));
                layer.wants = layer.wanted(size, sharp);
            }
            self.want(layers.iter().map(|layer| u64::from(layer.wants)).sum());
            // The smallest gets its part first, so that at least one of them is good.
            let mut order: Vec<usize> = (0..layers.len()).collect();
            order.sort_by_key(|index| layers[*index].wants);
            let mut left = given;
            for index in order {
                let layer = &mut layers[index];
                layer.given = left.min(layer.wants);
                left -= layer.given;
            }
            let mut out = Vec::new();
            let mut has_failed = false;
            for layer in &mut layers {
                let key = keys.iter().any(|rid| rid.is_none() || *rid == layer.rid);
                layer.key |= key;
                layer.sent.key_frames_wanted += u64::from(key);
                if !layer.encoding.active || layer.given == 0 || !layer.is_due(came) {
                    continue;
                }
                out.clear();
                if let Err(error) = layer.encode(&raw, sharp, &mut out) {
                    log::error!("Video cannot be encoded as {kind:?}: {}", error.0);
                    has_failed = true;
                    break;
                }
                for EncodedPicture { pts, key, data, .. } in out.drain(..) {
                    self.handle.write(Encoded {
                        mid: plan.sending.mid.clone(),
                        rid: layer.rid.clone(),
                        codec: known.codec.name,
                        payload: known.payload,
                        time: (pts.max(0) as u64) * 90 / 1000,
                        key_frame: key,
                        contiguous: true,
                        captured: None,
                        audio_level: None,
                        rotation: frame.rotation,
                        data: data.to_vec().into(),
                    });
                }
            }
            if has_failed {
                broken.push(known.codec.name);
                last_plan = None;
                layers.clear();
            }
            lock(&self.state).sent = layers.iter().map(|layer| layer.sent.clone()).collect();
        }
    }
}

/// The value of one parameter, as in "a=1;b=2".
fn parameter<'a>(parameters: &'a str, name: &str) -> Option<&'a str> {
    parameters.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// One of the sizes that are sent, usually the only one.
struct Layer {
    rid: Option<Arc<str>>,
    encoding: Encoding,
    codec: Codec,
    encoder: Option<(VideoSettings, Box<dyn VideoEncoder>)>,
    key: bool,
    frame_rate: f64,
    wants: u32,
    given: u32,
    /// How much smaller the picture is because of the network, and because of the computer.
    steps: usize,
    slow_steps: usize,
    changed: Option<Instant>,
    /// How long encoding takes, on average, in seconds.
    takes: f64,
    /// When the next picture is due, and when the last one was.
    due: Option<Instant>,
    last: Option<Instant>,
    times: VecDeque<Instant>,
    sent: Sent,
}

const STEPS: [f64; 6] = [1.0, 1.5, 2.0, 3.0, 4.0, 6.0];

fn update_layers(layers: &mut Vec<Layer>, plan: &Plan, codec: Codec) {
    let mut old = std::mem::take(layers);
    let rids = &plan.sending.rids;
    let wanted: Vec<_> = if rids.is_empty() {
        plan.encodings.first().map(|encoding| (None, encoding)).into_iter().collect()
    } else {
        let of = |rid: &Arc<str>| plan.encodings.iter().find(|e| e.rid.as_deref() == Some(rid));
        rids.iter().filter_map(|rid| Some((Some(rid.clone()), of(rid)?))).collect()
    };
    for (rid, encoding) in wanted {
        // It goes on without a new key picture if only the parameters have changed.
        let known = old.iter().position(|layer| layer.rid == rid && layer.codec == codec);
        let mut layer = match known {
            Some(index) => old.swap_remove(index),
            None => Layer {
                rid: rid.clone(),
                encoding: encoding.clone(),
                codec,
                encoder: None,
                key: true,
                frame_rate: 30.0,
                wants: 0,
                given: 0,
                steps: 0,
                slow_steps: 0,
                changed: None,
                takes: 0.0,
                due: None,
                last: None,
                times: VecDeque::new(),
                sent: Sent { rid, codec: Some(codec), limited_by: "none", ..Sent::default() },
            },
        };
        layer.encoding = encoding.clone();
        layer.sent.active = encoding.active;
        layers.push(layer);
    }
}

impl Layer {
    fn scale(&self) -> f64 {
        self.encoding.scale_down_by.unwrap_or(1.0).max(1.0)
    }

    fn scaled(&self, (width, height): (u32, u32), more: f64) -> (u32, u32) {
        let side = |length: u32| (f64::from(length) / self.scale() / more).max(1.0) as u32;
        (side(width), side(height))
    }

    fn wanted(&self, size: (u32, u32), sharp: bool) -> u32 {
        if !self.encoding.active {
            return 0;
        }
        let good = good_bitrate(self.scaled(size, 1.0), self.frame_rate, sharp) as u32;
        // A page may also ask for more than that.
        self.encoding.max_bitrate.map_or(good, |most| most.min(good.saturating_mul(3))).max(10_000)
    }

    fn is_due(&mut self, now: Instant) -> bool {
        let pause = Duration::from_secs_f64(1.0 / self.frame_rate.clamp(0.1, 1000.0));
        if self.encoding.max_framerate.is_none() || self.key {
            self.due = Some(now + pause);
            return true;
        }
        // Pictures do not come evenly.
        if self.due.is_some_and(|due| now + pause / 4 < due) {
            return false;
        }
        self.due = Some(match self.due {
            Some(due) if now < due + pause => due + pause,
            _ => now + pause,
        });
        true
    }

    /// Smaller pictures look better than ones with too few bits.
    fn choose_size(&mut self, size: (u32, u32), now: Instant, sharp: bool) {
        let needs = |steps: usize| {
            0.24 * good_bitrate(self.scaled(size, STEPS[steps]), self.frame_rate, false)
        };
        let (steps, slow) = (self.steps, self.slow_steps);
        let given = f64::from(self.given);
        let is_settled = self.changed.is_none_or(|at| now - at > SETTLE);
        // Text has to stay as it is. There are fewer pictures instead.
        let mut new = if sharp { 0 } else { steps };
        if !sharp && given < needs(steps) && (is_settled || given < needs(steps) / 2.0) {
            new = (steps..STEPS.len()).find(|steps| given >= needs(*steps)).unwrap_or(STEPS.len() - 1);
        } else if new > 0 && is_settled && given > 1.5 * needs(new - 1) {
            new -= 1;
        }
        let mut new_slow = if sharp { 0 } else { slow };
        let pause = 1.0 / self.frame_rate.clamp(1.0, 60.0);
        if !sharp && is_settled && self.sent.frames > 10 {
            if self.takes > 0.8 * pause && slow + 1 < STEPS.len() {
                new_slow += 1;
            } else if slow > 0 && self.takes < 0.25 * pause {
                new_slow -= 1;
            }
        }
        if (new, new_slow) != (steps, slow) {
            (self.steps, self.slow_steps) = (new, new_slow);
            self.changed = Some(now);
            if self.sent.frames > 0 {
                self.sent.size_changes += 1;
            }
        }
        self.sent.limited_by = match (self.steps, self.slow_steps) {
            (steps, slow) if slow > steps => "cpu",
            (0, _) if f64::from(self.given) >= 0.5 * f64::from(self.wants) => "none",
            _ => "bandwidth",
        };
    }

    fn encode(
        &mut self,
        picture: &RawPicture,
        sharp: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), crate::Failed> {
        let now = Instant::now();
        self.choose_size((picture.width, picture.height), now, sharp);
        let mut settings = VideoSettings {
            codec: self.codec,
            bitrate: self.given,
            frame_rate: self.frame_rate.round().clamp(1.0, 60.0) as u32,
            scale_down: self.scale() * STEPS[self.steps.max(self.slow_steps)],
            by_processor: false,
        };
        match &mut self.encoder {
            None => {
                let encoder = video_encoder(&settings)?;
                self.encoder = Some((settings, encoder));
                self.key = true;
            },
            Some((old, encoder)) => {
                let is_small = old.bitrate.abs_diff(settings.bitrate) * 20 < old.bitrate;
                if is_small && old.frame_rate.abs_diff(settings.frame_rate) < 5 {
                    (settings.bitrate, settings.frame_rate) = (old.bitrate, old.frame_rate);
                }
                if *old != settings {
                    *old = settings;
                    encoder.set(&settings)?;
                }
            },
        }
        let (_, encoder) = self.encoder.as_mut().expect("made above");
        encoder.encode(picture, self.key, out)?;
        let took = now.elapsed();
        self.takes += (took.as_secs_f64() - self.takes) / 8.0;
        self.last = Some(now);
        self.sent.target_bitrate = settings.bitrate;
        self.sent.encode_time += took;
        for picture in &*out {
            self.key = false;
            self.sent.frames += 1;
            self.sent.key_frames += u64::from(picture.key);
            self.sent.bytes += picture.data.len() as u64;
            self.sent.size = Some((picture.width, picture.height));
            self.times.push_back(now);
        }
        while self.times.front().is_some_and(|at| now - *at > Duration::from_secs(1)) {
            self.times.pop_front();
        }
        self.sent.frames_per_second = self.times.len() as f64;
        Ok(())
    }
}
