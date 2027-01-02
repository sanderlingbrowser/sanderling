//! Records tracks for `MediaRecorder`, as WebM with VP8 and Opus. Encoding and writing happen on a
//! thread of their own.

mod webm;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use servo_media::streams::MediaStreamType;

use crate::decode::Failed;
use crate::encode::{
    self, AudioEncoder, AudioSettings, Layout, PACKET, RawPicture, VideoEncoder, VideoSettings,
};
use crate::format::{Codec, Micros, SECOND};
use crate::jitter::RATE;
use crate::track::{Frame, Listener, Live, LiveSound, StreamTrack};
use webm::{Contents, Piece, Writer};

#[derive(Clone, Copy, Debug)]
pub struct RecordingSettings {
    /// Bits for each second.
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
    /// How often there is data without asking for it.
    pub timeslice: Option<Duration>,
}

/// What a recording tells, on its own thread.
#[derive(Debug)]
pub enum Recorded {
    /// The next part of the file. The parts together are the file.
    Data(Vec<u8>),
    Failed(String),
    /// The last one.
    Stopped,
}

enum Message {
    Live { is_video: bool, at: Instant, live: Live },
    /// When the page asked for it. The recording can be behind.
    Pause(Instant),
    Resume(Instant),
    Request,
    Stop(Instant),
}

/// A recording that goes on. It stops by itself when all its tracks have ended.
pub struct Recording {
    messages: Sender<Message>,
}

/// If the computer is too slow, pictures are left out from here on.
const MOST_PICTURES: usize = 3;
/// The same for sound, in pieces. This is several seconds, as holes in it are worse.
const MOST_SOUNDS: usize = 1000;
/// How far from the clock sound can be before it is put right. It comes in pieces, some of them late.
const MOST_OFF: Micros = SECOND / 10;
/// A longer gap in the sound is not filled with silence.
const MOST_SILENCE: Micros = 5 * SECOND;
/// Films can be cut, and played from, at key pictures.
const KEY_EVERY: Micros = 3 * SECOND;
/// For how long one track waits for the other, so that everything is in order in the file.
const ORDER: Micros = SECOND / 2;
const TICK: Duration = Duration::from_millis(100);

impl Recording {
    /// Records the first track of each kind that has not ended. None if there is none.
    pub fn start(
        tracks: &[StreamTrack],
        settings: RecordingSettings,
        tell: impl FnMut(Recorded) + Send + 'static,
    ) -> Option<Self> {
        let (messages, receiver) = channel();
        let began = Instant::now();
        let first = |kind| tracks.iter().find(|track| track.kind() == kind && !track.has_ended());
        let video = first(MediaStreamType::Video);
        let audio = first(MediaStreamType::Audio);
        if video.is_none() && audio.is_none() {
            return None;
        }
        let waiting = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        let listen = |track: &StreamTrack, is_video: bool| {
            let (messages, waiting) = (messages.clone(), waiting[usize::from(is_video)].clone());
            let most = if is_video { MOST_PICTURES } else { MOST_SOUNDS };
            track.listen(move |live| {
                if !matches!(live, Live::Ended) {
                    if waiting.load(Ordering::Relaxed) >= most {
                        return;
                    }
                    waiting.fetch_add(1, Ordering::Relaxed);
                }
                let _ = messages.send(Message::Live { is_video, at: Instant::now(), live });
            })
        };
        // The tracks go on also if the page forgets them.
        let held: Vec<StreamTrack> = video.into_iter().chain(audio).cloned().collect();
        let listeners: Vec<Listener> =
            held.iter().map(|track| listen(track, track.kind() == MediaStreamType::Video)).collect();
        let (has_video, has_audio) = (video.is_some(), audio.is_some());
        let run = move || {
            // The encoders of some systems have to stay on one thread.
            let recorder = Recorder {
                settings,
                tell: Box::new(tell),
                began,
                paused: None,
                left_out: Duration::ZERO,
                video: has_video.then(VideoPart::default),
                audio: has_audio.then(AudioPart::default),
                waiting,
                writer: None,
                pieces: Vec::new(),
                data: Vec::new(),
            };
            recorder.run(&receiver);
            drop((listeners, held));
        };
        thread::Builder::new().name("Recording".into()).spawn(run).ok()?;
        Some(Self { messages })
    }

    pub fn pause(&self) {
        let _ = self.messages.send(Message::Pause(Instant::now()));
    }

    pub fn resume(&self) {
        let _ = self.messages.send(Message::Resume(Instant::now()));
    }

    /// Asks for what there is so far, also if that is nothing.
    pub fn request(&self) {
        let _ = self.messages.send(Message::Request);
    }

    pub fn stop(&self) {
        let _ = self.messages.send(Message::Stop(Instant::now()));
    }
}

#[derive(Default)]
struct VideoPart {
    encoder: Option<Box<dyn VideoEncoder>>,
    ended: bool,
    size: Option<(u32, u32)>,
    /// When the last picture and the last key picture were.
    last: Option<Micros>,
    key: Option<Micros>,
    picture: Option<Arc<Frame>>,
}

#[derive(Default)]
struct AudioPart {
    encoder: Option<Box<dyn AudioEncoder>>,
    ended: bool,
    /// Interleaved, less than a packet of it after each round.
    ready: Vec<f32>,
    /// The time of the first sample in `ready`.
    time: Option<Micros>,
}

struct Recorder {
    settings: RecordingSettings,
    tell: Box<dyn FnMut(Recorded) + Send>,
    began: Instant,
    paused: Option<Instant>,
    /// How long it was paused in all.
    left_out: Duration,
    video: Option<VideoPart>,
    audio: Option<AudioPart>,
    /// How many messages with sound and with pictures have not been handled.
    waiting: [Arc<AtomicUsize>; 2],
    writer: Option<Writer>,
    /// What waits for the other track.
    pieces: Vec<Piece>,
    data: Vec<u8>,
}

const CHANNELS: usize = 2;

impl Recorder {
    fn run(mut self, messages: &Receiver<Message>) {
        let end = self.record(messages).unwrap_or_else(|error| {
            (self.tell)(Recorded::Failed(error.0));
            Instant::now()
        });
        // What there is of a recording that failed is given as well.
        let _ = self.finish(end);
        (self.tell)(Recorded::Data(std::mem::take(&mut self.data)));
        (self.tell)(Recorded::Stopped);
    }

    /// Returns when it was over.
    fn record(&mut self, messages: &Receiver<Message>) -> Result<Instant, Failed> {
        let mut sliced = Instant::now();
        loop {
            match messages.recv_timeout(TICK) {
                Ok(Message::Live { is_video, at, live }) => {
                    if !matches!(live, Live::Ended) {
                        self.waiting[usize::from(is_video)].fetch_sub(1, Ordering::Relaxed);
                    }
                    self.take(is_video, at, live)?;
                    let video = self.video.as_ref().is_none_or(|part| part.ended);
                    let audio = self.audio.as_ref().is_none_or(|part| part.ended);
                    if video && audio {
                        return Ok(at);
                    }
                },
                Ok(Message::Pause(at)) => self.paused = self.paused.or(Some(at)),
                Ok(Message::Resume(at)) => {
                    if let Some(since) = self.paused.take() {
                        self.left_out += at.saturating_duration_since(since);
                    }
                    // What was shown when it was paused is still there, if nothing moves.
                    if let Some(video) = &mut self.video {
                        video.key = None;
                    }
                },
                Ok(Message::Request) => {
                    self.write(false);
                    (self.tell)(Recorded::Data(std::mem::take(&mut self.data)));
                    sliced = Instant::now();
                },
                Err(RecvTimeoutError::Timeout) => {},
                Ok(Message::Stop(at)) => return Ok(at),
                Err(RecvTimeoutError::Disconnected) => return Ok(Instant::now()),
            }
            self.write(false);
            let due = self.settings.timeslice.is_some_and(|slice| sliced.elapsed() >= slice);
            if due && self.paused.is_none() && !self.data.is_empty() {
                sliced = Instant::now();
                (self.tell)(Recorded::Data(std::mem::take(&mut self.data)));
            }
        }
    }

    /// The time in the recording.
    fn time(&self, at: Instant) -> Micros {
        let at = self.paused.map_or(at, |paused| at.min(paused));
        let time = at.saturating_duration_since(self.began).saturating_sub(self.left_out);
        time.as_micros() as Micros
    }

    fn take(&mut self, is_video: bool, at: Instant, live: Live) -> Result<(), Failed> {
        let time = self.time(at);
        // What was made before the pause may only come now.
        let paused = self.paused.is_some_and(|paused| at > paused);
        match live {
            Live::Picture(frame) => {
                if let Some(video) = &mut self.video {
                    video.picture = Some(frame);
                }
                if !paused { self.picture(time) } else { Ok(()) }
            },
            Live::Sound(sound) if !paused => self.sound(time, &sound),
            Live::Sound(_) => Ok(()),
            Live::Ended => {
                match (is_video, &mut self.video, &mut self.audio) {
                    (true, Some(video), _) => video.ended = true,
                    (false, _, Some(audio)) => audio.ended = true,
                    _ => {},
                }
                Ok(())
            },
        }
    }

    /// Encodes the newest picture.
    fn picture(&mut self, time: Micros) -> Result<(), Failed> {
        let Some(video) = &mut self.video else {
            return Ok(());
        };
        let Some(frame) = &video.picture else {
            return Ok(());
        };
        let time = video.last.map_or(time, |last| time.max(last + 1000));
        let encoder = match &mut video.encoder {
            Some(encoder) => encoder,
            none => none.insert(encode::video_encoder(&VideoSettings {
                codec: Codec::Vp8,
                bitrate: self.settings.video_bitrate,
                frame_rate: 30,
                scale_down: 1.0,
                by_processor: false,
            })?),
        };
        let (width, height) = frame.size();
        let picture =
            RawPicture { pts: time, width, height, layout: Layout::Nv12, pixels: frame.upright() };
        let key = video.key.is_none_or(|key| time - key >= KEY_EVERY);
        let mut out = Vec::new();
        encoder.encode(&picture, key, &mut out)?;
        video.last = Some(time);
        for picture in out {
            if picture.key {
                video.key = Some(time);
            }
            video.size.get_or_insert((picture.width, picture.height));
            let (key, data) = (picture.key, picture.data);
            self.pieces.push(Piece { is_video: true, time, key, data });
        }
        Ok(())
    }

    /// `end` is when its last sample was made, about.
    fn sound(&mut self, end: Micros, sound: &LiveSound) -> Result<(), Failed> {
        let Some(audio) = &mut self.audio else {
            return Ok(());
        };
        let rate = Micros::from(RATE);
        let long = |frames: usize| frames as Micros * SECOND / rate;
        let start = (end - long(sound.samples.len())).max(0);
        let time = *audio.time.get_or_insert(start);
        let off = start - (time + long(audio.ready.len() / CHANNELS));
        if off < -MOST_OFF {
            // After a hold-up it comes all at once, and its time was filled with silence already.
            return Ok(());
        }
        if off > MOST_SILENCE {
            audio.ready.resize(audio.ready.len().next_multiple_of(PACKET * CHANNELS), 0.0);
            self.packets()?;
            if let Some(audio) = &mut self.audio {
                audio.time = Some(start);
            }
        } else if off > MOST_OFF {
            let missing = (off * rate / SECOND) as usize * CHANNELS;
            audio.ready.resize(audio.ready.len() + missing, 0.0);
        }
        if let Some(audio) = &mut self.audio {
            audio.ready.extend(sound.samples.iter().flatten());
        }
        self.packets()
    }

    fn packets(&mut self) -> Result<(), Failed> {
        let Some(AudioPart { encoder, ready, time: Some(time), .. }) = &mut self.audio else {
            return Ok(());
        };
        let encoder = match encoder {
            Some(encoder) => encoder,
            none => none.insert(encode::audio_encoder(&AudioSettings {
                channels: CHANNELS as u32,
                bitrate: self.settings.audio_bitrate,
                speech: false,
                fec: false,
                loss: 0,
                dtx: false,
            })?),
        };
        let mut done = 0;
        for packet in ready.chunks_exact(PACKET * CHANNELS) {
            done += packet.len();
            if let Some(data) = encoder.encode(packet)? {
                self.pieces.push(Piece { is_video: false, time: *time, key: true, data });
            }
            *time += PACKET as Micros * SECOND / Micros::from(RATE);
        }
        ready.drain(..done);
        Ok(())
    }

    /// Writes the pieces before which nothing can come any more, or all of them.
    fn write(&mut self, all: bool) {
        let now = self.time(Instant::now());
        let video = self.video.as_ref().map(|part| part.size);
        if self.writer.is_none() {
            // The size of the pictures is at the start of the file, so it waits for the first one.
            if self.pieces.is_empty() || video == Some(None) && !all {
                return;
            }
            let contents = Contents {
                video: video.flatten(),
                audio: self.audio.as_ref().map(|_| CHANNELS as u8),
            };
            self.writer = Some(Writer::new(contents, &mut self.data));
        }
        let Some(writer) = &mut self.writer else {
            return;
        };
        let newest = |is_video: bool| {
            let times = self.pieces.iter().filter(|piece| piece.is_video == is_video);
            times.map(|piece| piece.time).max().unwrap_or(0)
        };
        let until = match (&self.video, &self.audio) {
            _ if all => Micros::MAX,
            (Some(_), Some(_)) => newest(true).min(newest(false)).max(now - ORDER),
            _ => Micros::MAX,
        };
        self.pieces.sort_by_key(|piece| piece.time);
        let count = self.pieces.partition_point(|piece| piece.time <= until);
        for piece in self.pieces.drain(..count) {
            writer.write(&piece, &mut self.data);
        }
    }

    fn finish(&mut self, end: Instant) -> Result<(), Failed> {
        let end = self.time(end);
        let mut result = Ok(());
        // A film ends with its last picture. If nothing has moved for a while, this one comes again.
        if self.video.as_ref().is_some_and(|video| {
            video.encoder.is_some() && video.last.is_some_and(|last| end - last > SECOND / 10)
        }) {
            result = self.picture(end);
        }
        if let Some(audio) = &mut self.audio
            && !audio.ready.is_empty()
        {
            audio.ready.resize(PACKET * CHANNELS, 0.0);
            result = result.and(self.packets());
        }
        self.write(true);
        result
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;
    use std::sync::Mutex;

    use servo_base::generic_channel::GenericSharedMemory;

    use super::*;
    use crate::decode::{Picture, picture_size};
    use crate::demux::webm::Stream;
    use crate::track::Feed;

    fn picture(width: u32, height: u32, brightness: u8) -> Frame {
        let mut pixels = vec![128; picture_size(width, height)];
        pixels[..(width * height) as usize].fill(brightness);
        let pixels = GenericSharedMemory::from_bytes(&pixels);
        let picture = Picture::new(0, width, height, pixels, Default::default()).unwrap();
        Frame { picture, rotation: 0 }
    }

    fn sound(feed: &Feed, start: &mut usize, count: usize) {
        let samples = (*start..*start + count)
            .map(|at| [(at as f32 * 2.0 * PI * 440.0 / 48_000.0).sin() * 0.5; 2])
            .collect();
        *start += count;
        feed.sound(LiveSound { time: 0, samples });
    }

    type Heard = Arc<Mutex<Vec<Recorded>>>;

    fn record(tracks: &[StreamTrack], timeslice: Option<Duration>) -> (Recording, Heard) {
        let heard = Heard::default();
        let own = heard.clone();
        let settings =
            RecordingSettings { video_bitrate: 1_000_000, audio_bitrate: 64_000, timeslice };
        let tell = move |recorded| own.lock().unwrap().push(recorded);
        (Recording::start(tracks, settings, tell).unwrap(), heard)
    }

    fn file(heard: &Heard) -> (Vec<u8>, usize) {
        let start = Instant::now();
        while !matches!(heard.lock().unwrap().last(), Some(Recorded::Stopped)) {
            assert!(start.elapsed() < Duration::from_secs(20), "it does not stop");
            thread::sleep(Duration::from_millis(5));
        }
        let mut file = Vec::new();
        let mut parts = 0;
        for recorded in heard.lock().unwrap().drain(..) {
            match recorded {
                Recorded::Data(data) => {
                    parts += 1;
                    file.extend(data);
                },
                Recorded::Failed(reason) => panic!("{reason}"),
                Recorded::Stopped => {},
            }
        }
        (file, parts)
    }

    /// The times and keys of what is in it, for pictures and for sound.
    fn read(file: &[u8]) -> [Vec<(Micros, bool)>; 2] {
        let mut pieces = Vec::new();
        let mut stream = Stream::default();
        stream.push(file.to_vec().into(), &mut pieces).unwrap();
        stream.finish(&mut pieces);
        let mut found = [Vec::new(), Vec::new()];
        for piece in pieces {
            if let crate::demux::Piece::Sample(track, sample) = piece {
                found[track as usize - 1].push((sample.pts, sample.key));
            }
        }
        found
    }

    #[test]
    fn records_both() {
        let _alone = crate::decode::tests::alone();
        let (video, pictures) = StreamTrack::new(MediaStreamType::Video, || {});
        let (audio, sounds) = StreamTrack::new(MediaStreamType::Audio, || {});
        let (recording, heard) = record(&[video, audio], Some(Duration::from_millis(250)));
        let mut at = 0;
        // Slow computers take longer for a round.
        let mut slowest = Duration::ZERO;
        let mut go = |rounds: usize| {
            let start = Instant::now();
            for round in 0..rounds {
                let begin = Instant::now();
                for _ in 0..4 {
                    sound(&sounds, &mut at, 480);
                }
                pictures.picture(picture(320, 240, 50 + round as u8));
                thread::sleep(Duration::from_millis(40).saturating_sub(begin.elapsed()));
                slowest = slowest.max(begin.elapsed());
            }
            start.elapsed()
        };
        let mut long = go(20);
        recording.pause();
        go(15);
        recording.resume();
        long += go(20);
        recording.stop();
        let (long, slowest) = (long.as_micros() as Micros, slowest.as_micros() as Micros);
        let (file, parts) = file(&heard);
        assert!(parts >= 4, "{parts}");
        if let Ok(path) = std::env::var("SANDERLING_KEEP_RECORDING") {
            std::fs::write(path, &file).unwrap();
        }
        let [pictures, sounds] = read(&file);
        assert!(pictures.len() > 30 && pictures[0].1, "{pictures:?}");
        // Without the pause: 40 rounds of 40 ms, or more.
        for (name, times) in [("pictures", &pictures), ("sound", &sounds)] {
            let last = times.last().unwrap().0;
            let expected = long - 150_000 - slowest..long + 100_000;
            assert!(expected.contains(&last), "{name} until {last}, not in {expected:?}");
            assert!(times[0].0 < 100_000 + slowest, "{name} from {}", times[0].0);
            let largest = times.windows(2).map(|two| two[1].0 - two[0].0).max().unwrap();
            assert!(largest < 80_000 + 3 * slowest, "{name}: a hole of {largest}");
        }
    }

    #[test]
    fn a_pause_is_as_long_as_the_page_made_it() {
        let _alone = crate::decode::tests::alone();
        let (video, pictures) = StreamTrack::new(MediaStreamType::Video, || {});
        let start = Instant::now();
        let (recording, heard) = record(&[video], None);
        // These take longer than it takes to ask for a pause.
        for shade in 50..53 {
            pictures.picture(picture(3840, 2160, shade));
        }
        recording.pause();
        let paused = Instant::now();
        thread::sleep(Duration::from_secs(3));
        recording.resume();
        let pause = paused.elapsed();
        thread::sleep(Duration::from_millis(100));
        pictures.picture(picture(3840, 2160, 60));
        let long = (start.elapsed() - pause).as_micros() as Micros;
        recording.stop();
        let [pictures, _] = read(&file(&heard).0);
        let last = pictures.last().unwrap().0;
        assert!((long - 50_000..long + 10_000).contains(&last), "{last} instead of {long}");
    }

    #[test]
    fn stops_with_its_tracks() {
        let _alone = crate::decode::tests::alone();
        // Nothing moves, and then the size changes.
        let (video, pictures) = StreamTrack::new(MediaStreamType::Video, || {});
        pictures.picture(picture(64, 48, 99));
        let (recording, heard) = record(&[video.clone()], None);
        thread::sleep(Duration::from_millis(300));
        recording.request();
        pictures.picture(picture(48, 64, 99));
        thread::sleep(Duration::from_millis(300));
        drop(pictures);
        let (recorded, parts) = file(&heard);
        assert_eq!(parts, 2);
        let [pictures, _] = read(&recorded);
        assert!(pictures.last().unwrap().0 >= 550_000, "{pictures:?}");
        assert!(pictures.len() == 3 && pictures[1].1, "a new size needs a key: {pictures:?}");
        assert!(video.has_ended());
        let settings =
            RecordingSettings { video_bitrate: 1, audio_bitrate: 1, timeslice: None };
        assert!(Recording::start(&[video], settings, |_| {}).is_none());

        // Sound that comes only now and then, and pictures that never do.
        let (audio, sounds) = StreamTrack::new(MediaStreamType::Audio, || {});
        let (video, _pictures) = StreamTrack::new(MediaStreamType::Video, || {});
        let (recording, heard) = record(&[video, audio], None);
        let mut at = 0;
        sound(&sounds, &mut at, 4800);
        thread::sleep(Duration::from_millis(400));
        sound(&sounds, &mut at, 4800);
        // Much too much at once.
        sound(&sounds, &mut at, 48_000);
        sound(&sounds, &mut at, 48_000);
        recording.stop();
        let (recorded, _) = file(&heard);
        let [_, sounds] = read(&recorded);
        // Without pictures, sound is the second track all the same.
        let last = sounds.last().unwrap().0;
        assert!((380_000..1_500_000).contains(&last), "{last}");
        let holes = sounds.windows(2).filter(|two| two[1].0 - two[0].0 > 20_500).count();
        assert_eq!(holes, 0);
    }
}
