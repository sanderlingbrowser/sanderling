//! What `AudioContext`s need: a way to be heard, and a decoder for whole files.

use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use servo_base::id::PipelineId;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_media::ClientContextId;
use servo_media::audio::block::{Block, Chunk, FRAMES_PER_BLOCK_USIZE};
use servo_media::audio::decoder::{
    AudioDecoder, AudioDecoderCallbacks, AudioDecoderError, AudioDecoderOptions,
};
use servo_media::audio::audio_node::ChannelInterpretation;
use servo_media::audio::render_thread::{
    AudioRenderThreadMsg, SinkEosCallback, SinkStartedCallback,
};
use servo_media::audio::sink::{AudioSink, AudioSinkError, Speaker};
use servo_media::audio::{AudioBackend, AudioStreamReader};
use servo_media::streams::{MediaSocket, MediaStreamId, MediaStreamType};

use crate::decode::{self, Sound};
use crate::file::{File, Report};
use crate::format::{Kind, Micros, SECOND};
use crate::jitter::{Jitter, RATE, Resampler};
use crate::output::{self, BUFFER, Choice};
use crate::page_of;
use crate::resample::resample;
use crate::source::{Cursor, Next};
use crate::timer::Precise;
use crate::track::{Feed, Listener, Live, LiveSound, StreamTrack};

pub struct WebAudio;

impl AudioBackend for WebAudio {
    type Sink = Sink;

    fn make_decoder() -> Box<dyn AudioDecoder> {
        Box::new(FileDecoder)
    }

    fn make_sink() -> Result<Sink, AudioSinkError> {
        Ok(Sink::default())
    }

    fn make_streamreader(
        id: MediaStreamId,
        sample_rate: f32,
    ) -> Result<Box<dyn AudioStreamReader + Send>, AudioSinkError> {
        // One that is gone already is as silent as one that has ended.
        Ok(Box::new(Reader {
            track: StreamTrack::find(&id),
            sound: Arc::new(Mutex::new(Jitter::new(sample_rate as u32))),
            listener: Mutex::default(),
        }))
    }

    fn thread_started(id: &ClientContextId) {
        PAGE.set(page_of(id));
    }
}

/// Lets an `AudioContext` hear a track: a microphone, a call, or another context.
struct Reader {
    track: Option<StreamTrack>,
    sound: Arc<Mutex<Jitter>>,
    listener: Mutex<Option<Listener>>,
}

impl AudioStreamReader for Reader {
    fn pull(&self) -> Block {
        let mut frames = [[0.0; 2]; FRAMES_PER_BLOCK_USIZE];
        lock(&self.sound).mix(&mut frames);
        if frames.iter().all(|frame| *frame == [0.0; 2]) {
            return Block::default();
        }
        // Microphones have one channel, and pages look at the first one of what they get.
        let mut channels: Vec<f32> = frames.iter().map(|frame| frame[0]).collect();
        if frames.iter().any(|[left, right]| left != right) {
            channels.extend(frames.iter().map(|frame| frame[1]));
        }
        Block::for_vec(channels)
    }

    fn start(&self) {
        let sound = self.sound.clone();
        let listener = self.track.as_ref().map(|track| {
            track.listen(move |live| match live {
                Live::Sound(new) => lock(&sound).push(&new.samples),
                Live::Ended => lock(&sound).end(),
                Live::Picture(_) => {},
            })
        });
        *lock(&self.listener) = listener;
    }

    fn stop(&self) {
        *lock(&self.listener) = None;
    }
}

/// What `MediaStreamAudioDestinationNode` puts its sound in.
pub struct Socket {
    /// Only until the page has it.
    track: StreamTrack,
    feed: Feed,
}

impl Socket {
    pub fn new() -> (Self, MediaStreamId) {
        let (track, feed) = StreamTrack::new(MediaStreamType::Audio, || {});
        let id = track.id();
        (Self { track, feed }, id)
    }
}

impl MallocSizeOf for Socket {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl MediaSocket for Socket {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// How much sound of a track comes at once: 10 ms.
const PIECE: usize = RATE as usize / 100;

struct ToTrack {
    feed: Feed,
    resampler: Resampler,
    ready: Vec<Frame>,
    /// How many frames came before these.
    before: Micros,
}

impl ToTrack {
    fn push(&mut self, frames: impl Iterator<Item = Frame>) {
        self.resampler.push(&frames.collect::<Vec<_>>());
        while let Some(frame) = self.resampler.next(1.0) {
            self.ready.push(frame);
            if self.ready.len() == PIECE {
                let samples = std::mem::replace(&mut self.ready, Vec::with_capacity(PIECE));
                let time = self.before * SECOND / Micros::from(RATE);
                self.before += PIECE as Micros;
                self.feed.sound(LiveSound { time, samples });
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) type Frame = [f32; 2];

/// How much sound is kept ready for the device, and how much the device gets ahead. Together
/// they are the time between what a page does and when it is heard. They grow when the device
/// runs dry, as on a busy computer.
const READY: Duration = Duration::from_millis(20);
const AHEAD: Duration = Duration::from_millis(40);
const MOST_GROWTH: usize = 4;
/// A device that has not begun by then is not waited for.
const LONGEST_START: Duration = Duration::from_secs(3);
const _: () = assert!(AHEAD.as_millis() * MOST_GROWTH as u128 <= BUFFER.as_millis());

/// Where a running `AudioContext` puts its sound. It has a device and a thread only while it
/// runs.
pub struct Sink {
    /// Whose sound it is.
    page: Option<PipelineId>,
    shared: Arc<Shared>,
    speaker: Choice,
    setup: Mutex<Option<(u32, Sender<AudioRenderThreadMsg>)>>,
    running: Mutex<Option<Arc<AtomicBool>>>,
    /// If it goes to a track, and not to a device.
    track: Mutex<Option<ToTrack>>,
}

thread_local! {
    /// Whose sound this thread makes.
    static PAGE: Cell<Option<PipelineId>> = const { Cell::new(None) };
}

impl Default for Sink {
    fn default() -> Self {
        Self {
            page: PAGE.get(),
            track: Mutex::default(),
            shared: Arc::default(),
            speaker: Choice::default(),
            setup: Mutex::default(),
            running: Mutex::default(),
        }
    }
}

/// What waits for a device, and a thread that brings it there.
pub(crate) struct Shared {
    frames: Mutex<VecDeque<Frame>>,
    stopped: Condvar,
    starting: Mutex<Starting>,
    /// How many times `READY` and `AHEAD` are kept.
    growth: AtomicUsize,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            frames: Mutex::default(),
            stopped: Condvar::new(),
            starting: Mutex::default(),
            growth: AtomicUsize::new(1),
        }
    }
}

#[derive(Default)]
struct Starting {
    /// Whether the device has not taken anything yet.
    waits: bool,
    callbacks: Vec<SinkStartedCallback>,
}

impl Shared {
    fn frames(&self) -> MutexGuard<'_, VecDeque<Frame>> {
        self.frames.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn starting(&self) -> MutexGuard<'_, Starting> {
        self.starting.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn started(&self) {
        let mut starting = self.starting();
        starting.waits = false;
        let callbacks = std::mem::take(&mut starting.callbacks);
        drop(starting);
        callbacks.into_iter().for_each(|callback| callback());
    }

    /// Runs until `running` is unset. Every 10 ms, `fill` can add to the frames that wait, of which
    /// so many are needed, and `tell` says whether it goes on.
    pub(crate) fn play(
        &self,
        rate: u32,
        page: Option<PipelineId>,
        choice: &Choice,
        running: &AtomicBool,
        mut fill: impl FnMut(&mut VecDeque<Frame>, usize),
        tell: impl Fn() -> bool,
    ) {
        let ahead = frames_in(AHEAD, rate);
        // The device may have a smaller buffer than asked for.
        let open = || {
            let mut output = output::open(rate, page, choice);
            let size = output.room().unwrap_or(0);
            (output, size)
        };
        let (mut output, mut size) = open();
        let mut started = false;
        let mut next = Vec::new();
        // How much waited in the device after the last round, until it is known to take some.
        let mut waited = Some(0);
        // How many rounds in a row the device had nothing left.
        let mut dry = 0;
        let mut told = false;
        let begin = Instant::now();
        let _precise = Precise::new();
        while running.load(Ordering::Relaxed) {
            let written = output.room().and_then(|room| {
                let waiting = size.saturating_sub(room);
                if let Some(before) = waited
                    && (waiting < before || begin.elapsed() > LONGEST_START)
                {
                    waited = None;
                }
                let growth = self.growth.load(Ordering::Relaxed);
                // Once is normal: some devices take all there is when they begin.
                dry = if waited.is_none() && waiting == 0 { dry + 1 } else { 0 };
                if dry > 1 && growth < MOST_GROWTH {
                    self.growth.store(growth * 2, Ordering::Relaxed);
                }
                // While it runs dry, the clock would still leap to fill it.
                if waited.is_none()
                    && !told
                    && (dry == 0 || growth == MOST_GROWTH || begin.elapsed() > LONGEST_START)
                    && running.load(Ordering::Relaxed)
                {
                    told = true;
                    self.started();
                }
                let wanted = (ahead * growth).saturating_sub(waiting).min(room);
                next.clear();
                let mut frames = self.frames();
                fill(&mut frames, wanted);
                let count = wanted.min(frames.len());
                next.extend(frames.drain(..count));
                drop(frames);
                waited = waited.map(|_| waiting + next.len());
                if next.is_empty() { Ok(()) } else { output.write(&next) }
            });
            if written.is_err() {
                // The user has picked another device, or it was unplugged.
                (output, size) = open();
                started = false;
                continue;
            }
            if !started && !next.is_empty() {
                started = true;
                output.start();
            }
            if !tell() {
                return;
            }
            let frames = self.frames();
            if running.load(Ordering::Relaxed) {
                let _ = self.stopped.wait_timeout(frames, Duration::from_millis(10));
            }
        }
    }
}

fn frames_in(time: Duration, rate: u32) -> usize {
    (time.as_secs_f64() * f64::from(rate)) as usize
}

impl Sink {
    fn set_running(&self, new: Option<Arc<AtomicBool>>) {
        let mut running = self.running.lock().unwrap_or_else(|error| error.into_inner());
        let frames = self.shared.frames();
        if let Some(old) = std::mem::replace(&mut *running, new) {
            old.store(false, Ordering::Relaxed);
        }
        self.shared.stopped.notify_all();
        drop(frames);
        // Whoever waits for the one before must not wait for ever.
        self.shared.started();
    }

    fn setup(&self) -> MutexGuard<'_, Option<(u32, Sender<AudioRenderThreadMsg>)>> {
        self.setup.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.set_running(None);
    }
}

impl AudioSink for Sink {
    fn init(
        &self,
        sample_rate: f32,
        sender: Sender<AudioRenderThreadMsg>,
    ) -> Result<(), AudioSinkError> {
        *self.setup() = Some((sample_rate as u32, sender));
        Ok(())
    }

    fn init_stream(
        &self,
        _: u8,
        sample_rate: f32,
        socket: Box<dyn MediaSocket>,
    ) -> Result<(), AudioSinkError> {
        let socket: Box<dyn Any> = socket;
        if let Ok(socket) = socket.downcast::<Socket>() {
            let Socket { track, feed } = *socket;
            // The page has it now, or nobody.
            drop(track);
            *lock(&self.track) = Some(ToTrack {
                feed,
                resampler: Resampler::new(sample_rate as u32, RATE),
                ready: Vec::with_capacity(PIECE),
                before: 0,
            });
        }
        Ok(())
    }

    fn play(&self) -> Result<(), AudioSinkError> {
        let Some((rate, sender)) = self.setup().clone() else {
            return Ok(());
        };
        let running = Arc::new(AtomicBool::new(true));
        self.set_running(Some(running.clone()));
        self.shared.starting().waits = true;
        let (shared, page, speaker) = (self.shared.clone(), self.page, self.speaker.clone());
        std::thread::Builder::new()
            .name("WebAudioOutput".to_owned())
            .spawn(move || {
                let tell = || sender.send(AudioRenderThreadMsg::SinkNeedData).is_ok();
                shared.play(rate, page, &speaker, &running, |_, _| {}, tell);
            })
            .map(|_| ())
            .map_err(|error| AudioSinkError::Backend(error.to_string()))
    }

    fn set_speaker(&self, speaker: Speaker) {
        self.speaker.set(speaker);
    }

    fn when_started(&self, callback: SinkStartedCallback) {
        let mut starting = self.shared.starting();
        if starting.waits {
            starting.callbacks.push(callback);
        } else {
            drop(starting);
            callback();
        }
    }

    fn stop(&self) -> Result<(), AudioSinkError> {
        self.set_running(None);
        Ok(())
    }

    fn has_enough_data(&self) -> bool {
        self.setup()
            .as_ref()
            .is_none_or(|(rate, _)| {
                let growth = self.shared.growth.load(Ordering::Relaxed);
                self.shared.frames().len() >= frames_in(READY, *rate) * growth
            })
    }

    fn push_data(&self, mut chunk: Chunk) -> Result<(), AudioSinkError> {
        let mut silence = Block::default();
        let block = chunk.blocks.first_mut().unwrap_or(&mut silence);
        block.mix(2, ChannelInterpretation::Speakers);
        let frames = (block.data_chan(0).iter().zip(block.data_chan(1)))
            .map(|(left, right)| [*left, *right]);
        if let Some(track) = &mut *lock(&self.track) {
            track.push(frames);
        } else if self.setup().is_some() {
            self.shared.frames().extend(frames);
        }
        Ok(())
    }

    fn set_eos_callback(&self, _: SinkEosCallback) {}
}

/// How many samples a decoded file can have in all channels, as it was or at the new rate. This
/// is a gigabyte. A few bytes can stand for a lot of silence.
const MOST_SAMPLES: u64 = if cfg!(test) { 1 << 24 } else { 1 << 28 };

/// For `decodeAudioData`.
struct FileDecoder;

impl AudioDecoder for FileDecoder {
    fn decode(
        &self,
        data: Vec<u8>,
        callbacks: AudioDecoderCallbacks,
        options: Option<AudioDecoderOptions>,
    ) {
        let rate = options.unwrap_or_default().sample_rate as u32;
        match decode_file(data.into(), rate) {
            Ok(sound) => {
                callbacks.ready(sound.channels.len() as u32);
                for (number, channel) in sound.channels.into_iter().enumerate() {
                    callbacks.progress(Box::new(resample(channel, sound.rate, rate)), 1 << number);
                }
                callbacks.eos();
            },
            Err(reason) => callbacks.error(AudioDecoderError::Backend(reason)),
        }
    }
}

pub(crate) struct Decoded {
    /// All of the same length.
    channels: Vec<Vec<f32>>,
    rate: u32,
}

pub(crate) fn decode_file(data: Bytes, rate: u32) -> Result<Decoded, String> {
    let file = File::new();
    file.set_size(data.len() as u64);
    file.push(data);
    file.end();
    file.play();
    let failed = Arc::new(Mutex::new(None));
    let (feeder, failure, source) = (file.clone(), failed.clone(), file.source.clone());
    let report = move |report| {
        let reason = match report {
            Report::Started | Report::Length(_) => return true,
            Report::Fetch(_) => "the file is not complete",
            Report::Failed(reason) => reason,
        };
        *failure.lock().unwrap() = Some(reason);
        source.wake();
        false
    };
    let thread = std::thread::Builder::new()
        .name("AudioFeeder".to_owned())
        .spawn(move || feeder.feed(Arc::new(report)))
        .map_err(|error| error.to_string())?;
    let result = decode_all(&file, &failed, rate);
    file.close();
    let _ = thread.join();
    result
}

/// How long to wait for a sample before going on without what is missing.
const HOLE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 5000 });

fn decode_all(
    file: &File,
    failed: &Mutex<Option<&'static str>>,
    new_rate: u32,
) -> Result<Decoded, String> {
    let source = &file.source;
    let mut cursor = Cursor::default();
    let mut decoder = None;
    let mut sound = Sound::default();
    let mut decoded = Decoded { channels: Vec::new(), rate: 0 };
    let mut start: Option<Micros> = None;
    let mut errors = 0;
    loop {
        let version = source.version();
        let sample = match source.next(Kind::Audio, &mut cursor) {
            Next::Sample(track, sample) => {
                if decoder.is_none() {
                    decoder = Some(decode::audio(&track).map_err(|error| error.0)?);
                }
                sample
            },
            Next::End => break,
            Next::Missing => {
                if let Some(reason) = *failed.lock().unwrap() {
                    if decoded.channels.is_empty() {
                        return Err(reason.to_owned());
                    }
                    // What there is of a damaged file, as in other browsers.
                    break;
                }
                source.wait(version, HOLE);
                if source.version() == version {
                    // A hole in the file.
                    break;
                }
                continue;
            },
        };
        source.set_position(cursor.end());
        start.get_or_insert(sample.pts);
        if let Err(error) = decoder.as_mut().unwrap().decode(&sample, &mut sound) {
            errors += 1;
            if errors > 50 {
                return Err(error.0);
            }
            continue;
        }
        if sound.samples.is_empty() || sound.channels == 0 || sound.rate == 0 {
            continue;
        }
        if !decode::RATES.contains(&sound.rate) {
            return Err(format!("sound with a rate of {}", sound.rate));
        }
        if decoded.channels.is_empty() {
            decoded.rate = sound.rate;
            // The callbacks have a bit for each channel.
            decoded.channels = vec![Vec::new(); sound.channels.min(32) as usize];
        }
        if sound.rate != decoded.rate {
            continue;
        }
        let count = sound.channels as usize;
        // Whole frames only, so that all channels stay as long as each other.
        sound.samples.truncate(sound.samples.len() / count * count);
        if sound.samples.is_empty() {
            continue;
        }
        let length = (decoded.channels[0].len() + sound.samples.len() / count) as u64;
        let length = length.max(length * u64::from(new_rate) / u64::from(decoded.rate));
        if length * decoded.channels.len() as u64 > MOST_SAMPLES {
            return Err("the sound is too long".to_owned());
        }
        for (number, channel) in decoded.channels.iter_mut().enumerate() {
            let from = number.min(count - 1);
            channel.extend(sound.samples[from..].iter().step_by(count));
        }
    }
    if decoded.channels.is_empty() {
        return Err("there is no sound in this file".to_owned());
    }
    // Encoders add a little before and after, and the file says how much.
    let frames = |time: Micros| {
        let frames = i128::from(time) * i128::from(decoded.rate) + i128::from(SECOND / 2);
        (frames / i128::from(SECOND)).clamp(0, 1 << 40) as usize
    };
    let before = frames(start.unwrap_or(0).saturating_neg().max(0)).min(decoded.channels[0].len());
    let length = decoded.channels[0].len() - before;
    let wanted = source.duration().map_or(length, frames);
    let length = if (1..4096).contains(&length.saturating_sub(wanted)) && wanted > 0 { wanted } else { length };
    for channel in &mut decoded.channels {
        channel.drain(..before);
        channel.truncate(length);
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::*;

    /// From one context to another with another rate, by way of a track.
    #[test]
    fn through_a_track() {
        let (socket, id) = Socket::new();
        let track = StreamTrack::find(&id).unwrap();
        let sink = Sink::default();
        sink.init_stream(1, 44_100.0, Box::new(socket)).unwrap();
        let reader = WebAudio::make_streamreader(id, 16_000.0).unwrap();
        assert!(reader.pull().is_silence());
        reader.start();
        let mut heard = Vec::new();
        for block in tone(44_100, 128 * 345).chunks_exact(128) {
            sink.push_data(Chunk::new(Block::for_vec(block.to_vec()))).unwrap();
            // As many as belong to the same time.
            let made = heard.len() / 128;
            let due = (made + 1) as f64 * 128.0 / 16_000.0;
            let given = sink.track.lock().unwrap().as_ref().unwrap().before as f64 / 48_000.0;
            if given >= due {
                let block = reader.pull();
                assert_eq!(block.chan_count(), 1, "both sides are the same");
                heard.extend_from_slice(block.data_chan(0));
            }
        }
        // The first part is silent, and nothing of the tone is missing or twice.
        let start = heard.iter().position(|value| value.abs() > 0.4).unwrap();
        assert!((160..2400).contains(&start), "{start}");
        let steps = heard.windows(2).map(|two| (two[1] - two[0]).abs()).fold(0.0, f32::max);
        assert!(steps < 0.1, "{steps}");
        let loudest = heard[4000..].chunks(160).map(|part| part.iter().copied().fold(0.0, f32::max));
        assert!(loudest.fold(1.0, f32::min) > 0.45);

        track.stop();
        for _ in 0..40 {
            reader.pull();
        }
        assert!(reader.pull().is_silence());
    }

    fn tone(rate: u32, count: usize) -> Vec<f32> {
        (0..count)
            .map(|at| (at as f64 * 2.0 * PI * 440.0 / f64::from(rate)).sin() as f32 * 0.5)
            .collect()
    }

    #[test]
    fn other_rates() {
        for (from, to) in [(44100, 48000), (48000, 44100), (8000, 48000), (48000, 16000)] {
            let new = resample(tone(from, from as usize), from, to);
            assert_eq!(new.len(), to as usize);
            let wanted = tone(to, to as usize);
            let inside = 500..new.len() - 500;
            let most = new[inside.clone()]
                .iter()
                .zip(&wanted[inside])
                .map(|(new, wanted)| (new - wanted).abs())
                .fold(0.0, f32::max);
            assert!(most < 0.002, "{from} to {to}: off by {most}");
        }
    }

    /// With the device of this computer, or none.
    #[test]
    fn says_when_it_starts() {
        let sink = Sink::default();
        let (sender, wanted) = std::sync::mpsc::channel();
        sink.init(48_000.0, sender).unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let ask = || {
            let tell = tell.clone();
            sink.when_started(Box::new(move || tell.send(()).unwrap()));
        };
        ask();
        told.try_recv().expect("nothing to wait for");

        sink.play().unwrap();
        ask();
        assert!(told.try_recv().is_err(), "it cannot have started yet");
        let begin = Instant::now();
        while told.try_recv().is_err() {
            assert!(begin.elapsed() < 2 * LONGEST_START, "it has not started");
            let _ = wanted.recv_timeout(Duration::from_millis(5));
            while !sink.has_enough_data() {
                sink.push_data(Chunk::explicit_silence()).unwrap();
            }
        }
        ask();
        told.try_recv().expect("it has started");

        sink.stop().unwrap();
        sink.play().unwrap();
        ask();
        sink.stop().unwrap();
        told.recv_timeout(Duration::from_secs(1)).expect("it stopped before it started");
    }

    /// Whoever fills it comes too seldom for what is kept at first.
    #[test]
    fn keeps_up_when_busy() {
        let sink = Sink::default();
        let (sender, wanted) = std::sync::mpsc::channel();
        sink.init(48_000.0, sender).unwrap();
        sink.play().unwrap();
        let (mut blocks, mut begin) = (0, None);
        // At most this much can go through at a time, however long nobody came.
        let most = READY * MOST_GROWTH as u32;
        let (mut possible, mut came) = (Duration::ZERO, Instant::now());
        let opened = Instant::now();
        while begin.is_none_or(|begin: Instant| begin.elapsed() < Duration::from_secs(2)) {
            assert!(opened.elapsed() < Duration::from_secs(8), "it has not started");
            while !sink.has_enough_data() {
                sink.push_data(Chunk::explicit_silence()).unwrap();
                blocks += 1;
            }
            if begin.is_none() && !sink.shared.starting().waits {
                (blocks, begin, possible) = (0, Some(Instant::now()), Duration::ZERO);
            }
            std::thread::sleep(Duration::from_millis(60));
            // Busy computers let this loop or the device's come more seldom.
            let taken = wanted.try_iter().count() > 0;
            let since = std::mem::replace(&mut came, Instant::now()).elapsed();
            if taken {
                possible += since.min(most);
            }
        }
        let heard = (blocks * FRAMES_PER_BLOCK_USIZE) as f64 / 48_000.0;
        let possible = possible.as_secs_f64();
        assert!(
            (possible * 0.85..2.4).contains(&heard),
            "{heard} s of sound in 2 s, of {possible} possible"
        );
    }

    #[test]
    fn whole_files() {
        assert!(decode_file(Bytes::from_static(b"no sound at all, just text"), 48_000).is_err());
        assert!(decode_file(Bytes::new(), 48_000).is_err());
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/");
        for name in std::fs::read_dir(folder).unwrap().map(|file| file.unwrap().path()) {
            let short = name.file_name().unwrap().to_str().unwrap();
            let decoded = decode_file(std::fs::read(&name).unwrap().into(), 48_000);
            // How long it is, and how much longer it may be, as not all say what to leave out.
            let (seconds, more) = match short {
                "video.frag.mp4" | "large.frag.mp4" | "hevc.frag.mp4" | "ten-bits.frag.mp4"
                | "alpha.webm" | "second.webm" | "vp9.webm" | "av1.mp4" => {
                    assert!(decoded.is_err());
                    continue;
                },
                "tone.wav" => (2, 0),
                "index-first.mp4" | "index-last.mp4" => (6, 0),
                "long.mp4" => (25, 0),
                "both.webm" | "audio.frag.mp4" | "absolute.mp4" => (6, 2048),
                _ => (4, 512),
            };
            let decoded = decoded.unwrap();
            let length = decoded.channels[0].len();
            let wanted = seconds * decoded.rate as usize;
            assert!((wanted - 64.min(more)..=wanted + more).contains(&length), "{short}: {length}");
            assert!(decoded.channels[0].iter().any(|sample| sample.abs() > 0.05), "{short}");
        }
    }
}
