//! Plays small files as an element does, without a browser.

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sanderling_media::encode::{
    AudioSettings, Layout, RawPicture, VideoSettings, audio_encoder, can_encode, video_encoder,
};
use sanderling_media::{
    Codec, Host, LiveAudio, LiveVideo, MediaPlayer, MediaSource, Sound, StartDecoders, Type, parser,
    use_host,
};
use servo_base::generic_channel::{GenericCallback, GenericSharedMemory};
use servo_config::opts;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_media_player::metadata::Metadata;
use servo_media_player::video::{VideoFrame, VideoFrameRenderer};
use servo_media_player::{PlaybackState, Player, PlayerError, PlayerEvent};

#[path = "start/mod.rs"]
mod start;

fn use_channels_between_processes() {
    opts::initialize_options(opts::Opts { force_ipc: true, ..Default::default() });
}

/// The same tests also run with the decoders where pages in processes of their own have them, see
/// `host.rs` and `apart.rs`.
fn prepare() {
    static HOST: Once = Once::new();
    HOST.call_once(|| {
        start::show_warnings();
        let start: Option<StartDecoders> = match module_path!().split("::").next() {
            Some("host") => None,
            Some("apart") => Some(Box::new(start::start)),
            _ => return,
        };
        use_channels_between_processes();
        use_host(Host::new(start, sanderling_media::capture::Pages::default()).unwrap());
    });
}

/// They count pictures in a time, which only works if no other test uses the decoders.
fn alone() -> MutexGuard<'static, ()> {
    static RUNNING: Mutex<()> = Mutex::new(());
    RUNNING.lock().unwrap_or_else(|error| error.into_inner())
}

/// The virtual Macs of GitHub wake programs late, whatever they ask for: 10 ms take about 30, and
/// 40 ms up to 200. Pictures cannot be in time there. Everywhere else they have to be.
///
/// That comes and goes from one second to the next, so this looks while a film plays.
struct Waits(Arc<AtomicBool>, Option<JoinHandle<Vec<Duration>>>);

impl Waits {
    fn watch() -> Self {
        let ended = Arc::new(AtomicBool::new(false));
        let watcher = cfg!(target_os = "macos").then(|| {
            let ended = ended.clone();
            std::thread::spawn(move || {
                let mut times = Vec::new();
                while !ended.load(Ordering::Relaxed) {
                    let start = Instant::now();
                    std::thread::sleep(Duration::from_millis(10));
                    times.push(start.elapsed());
                }
                times
            })
        });
        Self(ended, watcher)
    }

    /// Whether more than one wait in ten took twice as long as it should.
    fn end_late(self) -> bool {
        self.0.store(true, Ordering::Relaxed);
        let times = self.1.map_or(Vec::new(), |watcher| watcher.join().unwrap());
        let late = times
            .iter()
            .filter(|time| **time > Duration::from_millis(20))
            .count();
        if late * 10 <= times.len() {
            return false;
        }
        println!(
            "{late} of {} waits ended late: no limits on lateness",
            times.len()
        );
        true
    }
}

fn read(name: &str) -> Vec<u8> {
    // The program can also be tried on another computer, with the files beside it.
    let beside = std::env::current_exe().unwrap().with_file_name("files").join(name);
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files").join(name);
    std::fs::read(beside).or_else(|_| std::fs::read(here)).unwrap()
}

/// Everywhere but on some Macs.
fn has_vp9() -> bool {
    let has = Type::parse("video/webm; codecs=vp9").can_append();
    assert!(has || cfg!(target_os = "macos"), "no decoder for VP9");
    has
}

#[test]
pub fn newer_kinds_of_video() {
    let _alone = alone();
    // Without sound, for computers that somebody is using.
    for (name, kind) in [("vp9.webm", "vp9"), ("av1.mp4", "av01.0.00M.08")] {
        let container = if name.ends_with("mp4") { "video/mp4" } else { "video/webm" };
        if !Type::parse(&format!("{container}; codecs=\"{kind}\"")).can_append() {
            println!("NO DECODER for {kind}");
            continue;
        }
        let mut element = Element::new(None, read(name), true);
        element.until("being ready", |element| element.ready);
        element.player.play().unwrap();
        element.until("the end", |element| element.ended);
        let (frames, late) = element.player.frame_counts();
        println!("{kind}: {frames} pictures, {late} late, {} shown", element.frames());
        assert!(frames > 30, "{frames} pictures of {name}");
    }
}

/// The size of each frame, and how bright it is on average.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<(i32, i32, f64)>>>);

impl MallocSizeOf for Screen {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl VideoFrameRenderer for Screen {
    fn render(&mut self, frame: VideoFrame) {
        let (pixels, _) = frame.planes().unwrap();
        let (width, height) = (frame.get_width(), frame.get_height());
        assert_eq!(pixels.len() as i32, width * height * 3 / 2);
        let count = (width * height) as usize;
        let sum: u64 = pixels[..count].iter().map(|value| u64::from(*value)).sum();
        self.0.lock().unwrap().push((width, height, sum as f64 / count as f64));
    }
}

/// Does what the browser's element does.
struct Element {
    player: MediaPlayer,
    events: Receiver<PlayerEvent>,
    screen: Screen,
    data: Vec<u8>,
    /// Where the current request is, or `None` if there is none.
    at: Option<usize>,
    ranges: bool,
    metadata: Option<Metadata>,
    ready: bool,
    ended: bool,
    position: f64,
    sought: Option<f64>,
    requests: usize,
}

impl Element {
    fn new(source: Option<Arc<MediaSource>>, data: Vec<u8>, ranges: bool) -> Self {
        prepare();
        let (sender, events) = channel();
        let events_to = GenericCallback::new(move |event: Result<PlayerEvent, _>| {
            let _ = sender.send(event.unwrap());
        })
        .unwrap();
        let screen = Screen::default();
        let renderer = Arc::new(Mutex::new(screen.clone()));
        let player = MediaPlayer::new(None, source, events_to, Some(renderer));
        player.set_seekable(ranges).unwrap();
        player.set_input_size(data.len() as u64).unwrap();
        Self {
            player,
            events,
            screen,
            data,
            at: Some(0),
            ranges,
            metadata: None,
            ready: false,
            ended: false,
            position: 0.0,
            sought: None,
            requests: 1,
        }
    }

    fn file(name: &str) -> Self {
        Self::new(None, read(name), true)
    }

    fn step(&mut self) {
        if let Some(at) = self.at.filter(|at| *at < self.data.len()) {
            let end = (at + 4096).min(self.data.len());
            self.at = Some(end);
            match self.player.push_data(self.data[at..end].to_vec()) {
                Ok(()) => {},
                Err(PlayerError::EnoughData) => self.at = None,
                Err(error) => panic!("{error:?}"),
            }
            if end == self.data.len() {
                self.player.end_of_stream().unwrap();
            }
        }
        while let Ok(event) = self.events.recv_timeout(Duration::from_millis(2)) {
            match event {
                PlayerEvent::MetadataUpdated(metadata) => self.metadata = Some(metadata),
                PlayerEvent::DurationChanged(duration) => {
                    self.metadata.as_mut().unwrap().duration = duration;
                },
                PlayerEvent::StateChanged(PlaybackState::Buffering) => self.ready = false,
                PlayerEvent::StateChanged(_) => self.ready = true,
                PlayerEvent::PositionChanged(position) => self.position = position,
                PlayerEvent::SeekDone(position) => self.sought = Some(position),
                PlayerEvent::EndOfStream => self.ended = true,
                PlayerEvent::Error(error) => panic!("{error}"),
                PlayerEvent::SeekData(offset, lock) => {
                    self.requests += 1;
                    self.at = Some(offset as usize);
                    assert!(self.ranges || offset == 0);
                    lock.unlock(true);
                },
                _ => {},
            }
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waited for {what}");
            self.step();
        }
    }

    fn seek(&mut self, time: f64) {
        self.sought = None;
        self.ended = false;
        self.player.seek(time).unwrap();
        self.until("a seek", |element| element.sought.is_some());
        assert!((self.sought.unwrap() - time).abs() < 0.05);
    }

    fn frames(&self) -> usize {
        self.screen.0.lock().unwrap().len()
    }

    fn duration(&self) -> f64 {
        self.metadata.as_ref().unwrap().duration.unwrap().as_secs_f64()
    }
}

#[test]
fn files() {
    let _alone = alone();
    for (name, ranges) in [("index-first.mp4", true), ("index-last.mp4", false), ("absolute.mp4", true)] {
        let mut element = Element::new(None, read(name), ranges);
        element.until("being ready", |element| element.ready);
        let metadata = element.metadata.clone().unwrap();
        assert_eq!((metadata.width, metadata.height), (320, 180));
        // This one does not say it at its start.
        assert!(name == "absolute.mp4" || (element.duration() - 6.0).abs() < 0.1);
        assert_eq!(element.frames(), 1, "the first picture shows before playing");

        let waits = Waits::watch();
        let start = Instant::now();
        element.player.play().unwrap();
        element.until("a second", |element| element.position >= 1.0);
        let time = start.elapsed().as_secs_f64();
        let waits_late = waits.end_late();
        let longest = if waits_late { 3.0 } else { 1.6 };
        assert!((0.8..longest).contains(&time), "a second took {time}");
        let (frames, late) = element.player.frame_counts();
        assert!((20..32).contains(&frames), "{frames} pictures, {late} late");
        let shown = element.frames();
        assert!(shown < 32 && (shown >= 20 || waits_late), "{shown} pictures shown, {late} late");

        element.player.set_playback_rate(4.0).unwrap();
        element.until("the end", |element| element.ended);
        let (position, duration) = (element.position, element.duration());
        assert!((duration - 6.0).abs() < 0.1, "{name}: {duration}");
        assert!((position - duration).abs() < 0.1, "{name}: {position} of {duration}");
    }
}

/// Samples are taken out of the file ten seconds ahead, so this has to go on in time.
#[test]
fn long_file() {
    let _alone = alone();
    let mut element = Element::file("long.mp4");
    element.until("being ready", |element| element.ready);
    element.player.set_playback_rate(2.0).unwrap();
    element.player.play().unwrap();
    while !element.ended {
        element.step();
        let position = element.position;
        assert!(element.ready, "it had to wait at {position}");
        // Running dry is not always seen, as there may be more at the last moment.
        let end = element.player.buffered().last().map_or(0.0, |range| range.end);
        assert!(position < 1.0 || end > (position + 8.0).min(24.9), "only up to {end} at {position}");
    }
    assert!((element.position - 25.0).abs() < 0.1, "{}", element.position);
    // The first picture is not counted. The last ones may come a little after the end is known.
    element.until("the last picture", |element| element.player.frame_counts().0 >= 623);
    let (frames, late) = element.player.frame_counts();
    assert!((623..=625).contains(&frames), "{frames} pictures, {late} late");
}

#[test]
fn seeking() {
    let _alone = alone();
    for name in ["index-first.mp4", "both.webm", "video.frag.mp4", "absolute.mp4"] {
        if name == "both.webm" && !has_vp9() {
            continue;
        }
        let mut element = Element::file(name);
        element.until("being ready", |element| element.ready);
        let before = element.frames();
        element.seek(4.5);
        assert_eq!(element.frames(), before + 1, "{name}");
        element.seek(0.5);
        element.player.play().unwrap();
        element.until("playing", |element| element.position > 1.0);
        element.seek(5.8);
        element.until("the end", |element| element.ended);
        element.seek(0.0);
        element.until("starting again", |element| element.position > 0.2 && element.position < 1.0);
    }
}

/// The decoder goes while a video waits, and comes back.
#[test]
fn after_waiting() {
    let _alone = alone();
    let wait = |element: &mut Element, time| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(time) {
            element.step();
        }
    };
    let mut element = Element::file("index-first.mp4");
    element.until("being ready", |element| element.ready);
    wait(&mut element, 1300);
    assert_eq!(element.frames(), 1);
    element.player.set_playback_rate(3.0).unwrap();
    let waits = Waits::watch();
    element.player.play().unwrap();
    element.until("the end", |element| element.ended);
    element.until("the last picture", |element| element.player.frame_counts().0 >= 148);
    let (frames, late) = element.player.frame_counts();
    assert!((148..=150).contains(&frames), "{frames} pictures, {late} late");
    assert!(late < 40 || waits.end_late(), "{late} late");

    wait(&mut element, 2300);
    element.seek(5.9);
    element.player.pause().unwrap();
    wait(&mut element, 200);
    element.seek(2.0);
    element.player.play().unwrap();
    element.until("going on", |element| element.position > 2.5);

    // The last pictures are still there after waiting.
    let mut element = Element::file("index-first.mp4");
    element.until("being ready", |element| element.ready);
    element.seek(5.9);
    let before = element.frames();
    wait(&mut element, 1300);
    element.player.play().unwrap();
    element.until("the end", |element| element.ended);
    element.until("the last pictures", |element| element.frames() > before);
}

#[test]
fn sound_files() {
    let _alone = alone();
    for (name, length) in
        [("tone.mp3", 4.0), ("tone.ogg", 4.0), ("tone-opus.ogg", 4.0), ("tone.wav", 2.0)]
    {
        let mut element = Element::file(name);
        element.until("being ready", |element| element.ready);
        assert!((element.duration() - length).abs() < 0.2, "{name}: {}", element.duration());
        element.seek(length / 2.0);
        element.player.play().unwrap();
        element.until("the end", |element| element.ended);
        assert!((element.position - length).abs() < 0.2, "{name}: {}", element.position);
    }
}

#[test]
fn damaged_files() {
    let _alone = alone();
    let mut data = read("index-first.mp4");
    let length = data.len();
    data[length / 2..length / 2 + 2000].fill(0x55);
    let mut element = Element::new(None, data, true);
    element.player.play().unwrap();
    element.player.set_playback_rate(4.0).unwrap();
    element.until("the end in spite of damage", |element| element.ended);

    // Every length and count in the index, one after the other, must not stop the process.
    let good = read("index-first.mp4");
    for at in (0..5000).step_by(41) {
        let mut data = good.clone();
        data[at..at + 4].fill(0xff);
        let element = Element::new(None, data, true);
        element.player.push_data(element.data.clone()).ok();
        element.player.end_of_stream().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The parts that end with a certain box: the start, then each fragment.
fn parts(data: &[u8]) -> Vec<Vec<u8>> {
    let mut parts = vec![Vec::new()];
    let mut rest = data;
    while !rest.is_empty() {
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let last = parts.last_mut().unwrap();
        last.extend_from_slice(&rest[..size]);
        if matches!(&rest[4..8], b"moov" | b"mdat") {
            parts.push(Vec::new());
        }
        rest = &rest[size..];
    }
    // What is left has only an index of the fragments.
    parts.pop();
    parts
}

fn close(ranges: &[Range<f64>], wanted: &[Range<f64>]) -> bool {
    ranges.len() == wanted.len()
        && ranges
            .iter()
            .zip(wanted)
            .all(|(one, other)| {
                (one.start - other.start).abs() < 0.1 && (one.end - other.end).abs() < 0.1
            })
}

#[test]
fn media_source() {
    let _alone = alone();
    let source = Arc::new(MediaSource::new());
    let audio = source.add_buffer(parser("audio/mp4").unwrap());
    let video = source.add_buffer(parser("video/mp4").unwrap());
    let mut element = Element::new(Some(source.clone()), Vec::new(), true);
    let (sound, small, large) = (
        parts(&read("audio.frag.mp4")),
        parts(&read("video.frag.mp4")),
        parts(&read("large.frag.mp4")),
    );
    assert_eq!(small.len(), 7, "a start and a fragment for each second");
    let append = |buffer, part: &Vec<u8>| {
        // In pieces, as they come from the network.
        for piece in part.chunks(1000) {
            source.append(buffer, Bytes::copy_from_slice(piece)).unwrap();
        }
    };

    let started = source.append(audio, Bytes::from(sound[0].clone())).unwrap().started;
    assert_eq!(started, Some((true, false)));
    append(video, &small[0]);
    element.until("metadata", |element| element.metadata.is_some());
    assert!(!element.ready);
    source.set_duration(6.0);

    element.player.play().unwrap();
    sound[1..].iter().for_each(|part| append(audio, part));
    append(video, &small[1]);
    append(video, &small[2]);
    assert!(close(&source.buffered(video), &[0.0..2.0]), "{:?}", source.buffered(video));
    assert!(close(&source.buffered(audio), &[0.0..6.0]), "{:?}", source.buffered(audio));
    assert!(close(&element.player.buffered(), &[0.0..2.0]));
    element.until("running out", |element| element.position > 1.5 && !element.ready);
    assert!(element.position < 2.1);

    // Another quality takes over, and later replaces what was there.
    append(video, &large[0]);
    append(video, &large[3]);
    append(video, &large[4]);
    element.until("the other size", |element| {
        element.screen.0.lock().unwrap().last().unwrap().0 == 640
    });
    append(video, &small[0]);
    append(video, &small[5]);
    append(video, &small[6]);
    append(video, &large[0]);
    append(video, &large[6]);
    assert!(close(&source.buffered(video), &[0.0..6.0]), "{:?}", source.buffered(video));

    source.remove(video, 0.0..1.0);
    assert!(close(&source.buffered(video), &[1.0..6.0]), "{:?}", source.buffered(video));
    source.set_ended(true);
    element.player.set_playback_rate(2.0).unwrap();
    element.until("the end", |element| element.ended);
    let sizes: Vec<i32> = element.screen.0.lock().unwrap().iter().map(|frame| frame.0).collect();
    let mut changes = sizes.clone();
    changes.dedup();
    assert_eq!(changes, [320, 640, 320, 640]);

    // Not there: waits, and goes on when it is appended.
    element.player.seek(0.5).unwrap();
    element.sought = None;
    for _ in 0..50 {
        element.step();
    }
    assert!(element.sought.is_none());
    append(video, &small[0]);
    append(video, &small[1]);
    element.until("the seek", |element| element.sought.is_some());
}

#[test]
fn webm_media_source() {
    let _alone = alone();
    let source = Arc::new(MediaSource::new());
    let both = source.add_buffer(parser("video/webm").unwrap());
    let mut element = Element::new(Some(source.clone()), Vec::new(), true);
    source.append(both, Bytes::from(read("both.webm"))).unwrap();
    source.set_ended(true);
    element.player.set_playback_rate(3.0).unwrap();
    element.player.set_mute(true).unwrap();
    element.player.play().unwrap();
    element.until("the end", |element| element.ended);
    assert!((element.position - 6.0).abs() < 0.1);
}

#[test]
fn kinds() {
    // To ask for VP9 takes a decoder, and on virtual Macs its end holds up all others.
    let _alone = alone();
    prepare();
    let probably = |kind| Type::parse(kind).support() == servo_media::SupportsMediaType::Probably;
    assert!(probably("video/mp4; codecs=\"avc1.4d401f, mp4a.40.2\""));
    assert_eq!(probably("video/webm; codecs=vp9"), has_vp9());
    assert!(probably("audio/webm;codecs=\"opus\""));
    assert!(!probably("video/mp4"));
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        assert!(probably("video/mp4; codecs=\"hvc1.1.6.L93.B0\""));
    }
    assert!(!probably("video/mp4; codecs=\"hvc1.2.4.L93.B0\""));
    assert!(!probably("video/webm; codecs=\"hvc1.1.6.L93.B0\""));
    // More than eight bits, which would have to be drawn in another way.
    assert!(!probably("video/webm; codecs=\"vp09.02.51.10.01.09.16.09.00\""));
    assert!(!probably("audio/mp4; codecs=\"avc1.4d401f\""));
    let long = Type::parse("video/webm; codecs=\"vp09.00.51.08.01.01.01.01.00\"; width=99");
    assert_eq!(long.can_append(), has_vp9());
    assert!(!Type::parse("audio/mpeg").can_append());
}

/// Nobody notices that a graphics card fails in the middle of a film.
#[test]
#[cfg(target_os = "linux")]
fn on_a_card() {
    let _alone = alone();
    let (_, module) = module_path!().split_once("::").unwrap_or_default();
    let test = [module, "film_on_a_card"].join("::");
    for fault in ["", "60"] {
        start::card::run(test.trim_start_matches(':'), fault);
    }
}

/// Does nothing unless it was started by [`on_a_card`].
#[test]
#[cfg(target_os = "linux")]
fn film_on_a_card() {
    let Some(fault) = start::card::fault() else {
        return;
    };
    let mut element = Element::file("large.frag.mp4");
    element.until("being ready", |element| element.ready);
    element.player.set_playback_rate(2.0).unwrap();
    element.player.play().unwrap();
    element.until("the end", |element| element.ended);
    element.until("the last picture", |element| element.player.frame_counts().0 >= 149);
    // All of them, and no more: the ones around the failure come once.
    assert!((149..=150).contains(&element.player.frame_counts().0));

    // The card paints everything in the same brightness.
    let screen = element.screen.0.lock().unwrap();
    let painted: Vec<bool> = screen.iter().map(|(.., bright)| *bright == 150.0).collect();
    let mut changes = painted.clone();
    changes.dedup();
    let video = Type::parse("video/mp4; codecs=\"avc1.4d401f\"");
    let stream = sanderling_media::Stream { width: 1920, height: 1080, bitrate: 5_000_000, rate: 60.0 };
    let playing = video.playing(Some(stream), true);
    assert!(playing.supported && playing.smooth && playing.power_efficient);
    match fault.as_str() {
        "" => assert_eq!(changes, [true]),
        _ => {
            assert_eq!(changes, [true, false]);
            let count = painted.iter().filter(|painted| **painted).count();
            assert!((30..=61).contains(&count), "{count}");
        },
    }
    drop(screen);

    // The settings count from the next film on, also when another process decodes.
    sanderling_media::set_hardware_decoding(false);
    let mut element = Element::file("large.frag.mp4");
    element.until("a picture", |element| element.frames() > 0);
    assert_ne!(element.screen.0.lock().unwrap()[0].2, 150.0);
    println!("saw it all");
}

/// Both ends of a call: what the page's side of it sends and gets.
#[test]
fn a_call() {
    prepare();
    let _alone = alone();
    assert!(can_encode(Codec::Vp8) && can_encode(Codec::Opus) && !can_encode(Codec::Vp9));
    for codec in [Codec::Vp8, Codec::H264] {
        if !can_encode(codec) {
            println!("No encoder for {codec:?} here");
            continue;
        }
        let mut settings =
            VideoSettings { codec, bitrate: 400_000, frame_rate: 30, scale_down: 1.0, by_processor: false };
        let mut encoder = video_encoder(&settings).unwrap();
        let mut decoder = LiveVideo::new(codec, false).unwrap();
        for at in 0..60 {
            if at == 30 {
                (settings.scale_down, settings.bitrate) = (2.0, 100_000);
                encoder.set(&settings).unwrap();
            }
            let mut pixels = vec![128; Layout::Nv12.size(320, 240)];
            pixels[..320 * 240].fill(60 + at as u8 * 2);
            let pixels = GenericSharedMemory::from_vec(pixels);
            let picture = RawPicture { pts: at * 33_333, width: 320, height: 240, layout: Layout::Nv12, pixels };
            let (mut encoded, mut decoded) = (Vec::new(), Vec::new());
            encoder.encode(&picture, false, &mut encoded).unwrap();
            assert_eq!(encoded.len(), 1);
            assert_eq!(encoded[0].key, at % 30 == 0);
            decoder.decode(&encoded[0].data, encoded[0].pts, &mut decoded).unwrap();
            assert_eq!(decoded.len(), 1, "{codec:?} at {at} came late");
            let size = if at < 30 { (320, 240) } else { (160, 120) };
            assert_eq!((decoded[0].width, decoded[0].height), size);
            assert_eq!(decoded[0].pts, at * 33_333);
            let bright = decoded[0].pixels[size.0 as usize * 50 + 70];
            assert!(bright.abs_diff(60 + at as u8 * 2) <= 3, "{bright} at {at}");
        }
        let small = GenericSharedMemory::from_vec(vec![0; 10]);
        let bad = RawPicture { pts: 0, width: 320, height: 240, layout: Layout::Bgra, pixels: small };
        assert!(encoder.encode(&bad, false, &mut Vec::new()).is_err());
    }
    let settings =
        AudioSettings { channels: 2, bitrate: 64_000, speech: false, fec: false, loss: 0, dtx: false };
    let mut encoder = audio_encoder(&settings).unwrap();
    let mut decoder = LiveAudio::new(2).unwrap();
    let mut sound = Sound::default();
    for at in 0..50 {
        let wave = |at: usize| (at as f32 * 0.06).sin() * 0.5;
        let samples: Vec<f32> = (at * 960..(at + 1) * 960).flat_map(|at| [wave(at); 2]).collect();
        let packet = encoder.encode(&samples).unwrap().unwrap();
        match at % 10 {
            9 => decoder.conceal(20_000, None, &mut sound).unwrap(),
            _ => decoder.decode(&packet, &mut sound).unwrap(),
        }
        assert_eq!((sound.samples.len(), sound.rate, sound.channels), (1920, 48_000, 2));
        let power = sound.samples.iter().map(|value| value * value).sum::<f32>() / 1920.0;
        assert!(at == 0 || (0.08..0.16).contains(&power), "{power} at {at}");
    }
    assert!(encoder.encode(&[0.0; 3]).is_err());
}
