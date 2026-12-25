//! What `AudioContext`s need: a way to be heard, and a decoder for whole files.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use servo_media::audio::block::{Chunk, FRAMES_PER_BLOCK_USIZE};
use servo_media::audio::decoder::{
    AudioDecoder, AudioDecoderCallbacks, AudioDecoderError, AudioDecoderOptions,
};
use servo_media::audio::audio_node::ChannelInterpretation;
use servo_media::audio::render_thread::{
    AudioRenderThreadMsg, SinkEosCallback, SinkStartedCallback,
};
use servo_media::audio::sink::{AudioSink, AudioSinkError};
use servo_media::audio::{AudioBackend, AudioStreamReader};
use servo_media::streams::{MediaSocket, MediaStreamId};
use servo_media_dummy::{DummyBackend, DummyStreamReader};

use crate::decode::{self, Sound};
use crate::file::{File, Report};
use crate::format::{Kind, Micros, SECOND};
use crate::output::{self, BUFFER};
use crate::source::{Cursor, Next};
use crate::timer::Precise;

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
        // For microphones and calls, of which there are none.
        <DummyBackend as AudioBackend>::make_streamreader(id, sample_rate)
            .or_else(|_| Ok(Box::new(DummyStreamReader)))
    }
}

type Frame = [f32; 2];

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
#[derive(Default)]
pub struct Sink {
    shared: Arc<Shared>,
    setup: Mutex<Option<(u32, Sender<AudioRenderThreadMsg>)>>,
    running: Mutex<Option<Arc<AtomicBool>>>,
}

struct Shared {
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

    /// Runs until `running` is unset.
    fn play(&self, rate: u32, running: &AtomicBool, sender: &Sender<AudioRenderThreadMsg>) {
        let ahead = frames_in(AHEAD, rate);
        // The device may have a smaller buffer than asked for.
        let open = || {
            let mut output = output::open(rate);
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
            if sender.send(AudioRenderThreadMsg::SinkNeedData).is_err() {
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

    fn init_stream(&self, _: u8, _: f32, _: Box<dyn MediaSocket>) -> Result<(), AudioSinkError> {
        // Goes to a recording or a call, of which there are none.
        Ok(())
    }

    fn play(&self) -> Result<(), AudioSinkError> {
        let Some((rate, sender)) = self.setup().clone() else {
            return Ok(());
        };
        let running = Arc::new(AtomicBool::new(true));
        self.set_running(Some(running.clone()));
        self.shared.starting().waits = true;
        let shared = self.shared.clone();
        std::thread::Builder::new()
            .name("WebAudioOutput".to_owned())
            .spawn(move || shared.play(rate, &running, &sender))
            .map(|_| ())
            .map_err(|error| AudioSinkError::Backend(error.to_string()))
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
        if self.setup().is_none() {
            return Ok(());
        }
        let mut frames = self.shared.frames();
        match chunk.blocks.first_mut() {
            Some(block) if !block.is_silence() => {
                block.mix(2, ChannelInterpretation::Speakers);
                let (left, right) = (block.data_chan(0), block.data_chan(1));
                frames.extend(left.iter().zip(right).map(|(left, right)| [*left, *right]));
            },
            _ => frames.extend([[0.0; 2]; FRAMES_PER_BLOCK_USIZE]),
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

/// How many samples on each side go into a new one.
const REACH: usize = 16;

/// Changes the rate with a windowed sinc filter.
fn resample(samples: Vec<f32>, from: u32, to: u32) -> Vec<f32> {
    if from == to || to == 0 || from == 0 {
        return samples;
    }
    let divisor = {
        let (mut a, mut b) = (from, to);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let (step, phases) = ((from / divisor) as usize, (to / divisor) as usize);
    // Frequencies that the new rate cannot have are left out.
    let cutoff = (f64::from(to) / f64::from(from)).min(1.0);
    let reach = (REACH as f64 / cutoff).ceil() as usize;
    let weight = |distance: f64| {
        let x = distance * cutoff;
        if x.abs() >= REACH as f64 {
            return 0.0;
        }
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let window = 0.5 + 0.5 * (PI * x / REACH as f64).cos();
        sinc * window * cutoff
    };
    let width = 2 * reach;
    let filters: Vec<f32> = (0..phases)
        .flat_map(|phase| {
            let part = phase as f64 / phases as f64;
            let weights: Vec<f64> =
                (0..width).map(|tap| weight(tap as f64 + 1.0 - reach as f64 - part)).collect();
            let sum: f64 = weights.iter().sum();
            weights.into_iter().map(move |weight| (weight / sum) as f32)
        })
        .collect();
    let count = (samples.len() as u64 * u64::from(to)).div_ceil(u64::from(from)) as usize;
    let mut padded = vec![0.0; reach - 1];
    padded.extend_from_slice(&samples);
    padded.resize(padded.len() + reach + 1, 0.0);
    (0..count)
        .map(|number| {
            let (at, phase) = (number * step / phases, number * step % phases);
            let filter = &filters[phase * width..][..width];
            padded[at..].iter().zip(filter).map(|(sample, weight)| sample * weight).sum()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
                "video.frag.mp4" | "large.frag.mp4" | "alpha.webm" => {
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
