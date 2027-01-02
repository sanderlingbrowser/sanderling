//! Plays files as the browser would, and says how that went: which codecs there are, whether each
//! picture came in time, and how much processor time it took. It opens no window.
//!
//! `probe [--sound | --steps | --memory] FILE...` plays without sound unless told otherwise, and then very
//! softly. `--steps` jumps, pauses and turns the sound on and off, and says whether each of
//! them left the video playing. `--memory` opens all files at once and says how much memory
//! and how many threads the program has, before, while and after they play.

use std::path::Path;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sanderling_media::{MediaPlayer, MediaSource, Type};
use servo_base::generic_channel::GenericCallback;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_media_player::video::{VideoFrame, VideoFrameRenderer};
use servo_media_player::{Player, PlayerEvent};

#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<(Instant, i32, i32, [f64; 3])>>>);

impl MallocSizeOf for Screen {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl VideoFrameRenderer for Screen {
    fn render(&mut self, frame: VideoFrame) {
        let (pixels, _) = frame.planes().unwrap();
        let (width, height) = (frame.get_width(), frame.get_height());
        let (bright, colors) = pixels.split_at((width * height) as usize);
        let mean = |values: &mut dyn Iterator<Item = &u8>| {
            let (mut sum, mut count) = (0, 0);
            for value in values.step_by(7) {
                sum += u64::from(*value);
                count += 1;
            }
            sum as f64 / f64::from(count)
        };
        let means = [
            mean(&mut bright.iter()),
            mean(&mut colors.iter().step_by(2)),
            mean(&mut colors.iter().skip(1).step_by(2)),
        ];
        self.0.lock().unwrap().push((Instant::now(), width, height, means));
    }
}

/// What `--steps` does, one after the other, for a second and a half each.
const STEPS: [(&str, fn(&MediaPlayer)); 9] = [
    ("start without sound", |_| {}),
    ("sound on and jump to 3", |player| {
        let _ = player.set_mute(false);
        let _ = player.seek(3.0);
    }),
    ("jump to 1", |player| drop(player.seek(1.0))),
    ("pause", |player| drop(player.pause())),
    ("play", |player| drop(player.play())),
    ("sound off", |player| drop(player.set_mute(true))),
    ("sound on", |player| drop(player.set_mute(false))),
    ("jump to 0.5 and pause", |player| {
        let _ = player.pause();
        let _ = player.seek(0.5);
    }),
    ("play", |player| drop(player.play())),
];

fn play(path: &Path, sound: bool, steps: bool) {
    let data = std::fs::read(path).unwrap();
    let screen = Screen::default();
    let (sender, events) = channel();
    let callback = GenericCallback::new(move |event| {
        let _ = sender.send(event.unwrap());
    });
    let player = MediaPlayer::new(
        None,
        None::<Arc<MediaSource>>,
        callback.unwrap(),
        Some(Arc::new(Mutex::new(screen.clone()))),
    );
    let _ = player.set_mute(!sound);
    let _ = player.set_volume(0.002);
    let _ = player.set_input_size(data.len() as u64);
    let _ = player.set_seekable(true);
    let start = Instant::now();
    let mut at = Some(0);
    let mut end = None;
    let mut step = 0;
    let mut since: Option<(Instant, Option<f64>)> = None;
    while start.elapsed() < Duration::from_secs(40) {
        if steps && since.is_some_and(|(since, _)| since.elapsed() > Duration::from_millis(1500)) {
            let (_, before) = since.unwrap();
            println!("  {}: from {before:.2?} to {end:.2?}", STEPS[step].0);
            step += 1;
            let Some((_, change)) = STEPS.get(step) else {
                break;
            };
            change(&player);
            since = Some((Instant::now(), end));
        }
        if let Some(from) = at {
            let piece = &data[from..data.len().min(from + (1 << 16))];
            at = Some(from + piece.len()).filter(|at| *at < data.len());
            if player.push_data(piece.to_vec()).is_err() {
                at = None;
            } else if at.is_none() {
                let _ = player.end_of_stream();
            }
        }
        let time = if at.is_some() { Duration::ZERO } else { Duration::from_millis(50) };
        match events.recv_timeout(time) {
            Ok(PlayerEvent::SeekData(from, lock)) => {
                at = Some(from as usize).filter(|at| *at < data.len());
                lock.unlock(true);
            },
            Ok(PlayerEvent::MetadataUpdated(metadata)) => {
                println!(
                    "  {:?} {}x{} video {:?} audio {:?} after {:?}",
                    metadata.duration,
                    metadata.width,
                    metadata.height,
                    metadata.video_tracks,
                    metadata.audio_tracks,
                    start.elapsed()
                );
                let _ = player.play();
                since = Some((Instant::now(), None));
            },
            Ok(PlayerEvent::PositionChanged(position)) => end = Some(position),
            Ok(PlayerEvent::EndOfStream) if !steps => break,
            Ok(PlayerEvent::SeekDone(position)) => println!("  jumped to {position:.2}"),
            Ok(PlayerEvent::Error(reason)) => {
                println!("  FAILED: {reason}");
                break;
            },
            _ => {},
        }
    }
    let frames = screen.0.lock().unwrap();
    println!("  ended at {end:?} after {:?}", start.elapsed());
    if let Some((first, width, height, means)) = frames.first() {
        let mut gaps: Vec<_> =
            frames.windows(2).map(|pair| (pair[1].0 - pair[0].0).as_secs_f64() * 1000.0).collect();
        gaps.sort_by(f64::total_cmp);
        println!(
            "  first picture after {:?}, {width}x{height}, means {means:.0?}; {} shown, {:?} \
             counted and late; between them {:.1} ms, at most {:.1}",
            *first - start,
            frames.len(),
            player.frame_counts(),
            gaps.get(gaps.len() / 2).unwrap_or(&0.0),
            gaps.last().unwrap_or(&0.0)
        );
    }
}

#[cfg(windows)]
fn memory() -> String {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        sizes: [usize; 9],
    }
    #[repr(C)]
    struct Thread {
        size: u32,
        usage: u32,
        id: u32,
        process: u32,
        rest: [i32; 3],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetCurrentProcessId() -> u32;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, size: u32) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> isize;
        fn Thread32First(snapshot: isize, thread: *mut Thread) -> i32;
        fn Thread32Next(snapshot: isize, thread: *mut Thread) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    let size = size_of::<Counters>() as u32;
    let mut counters = Counters { size, ..Default::default() };
    let mut thread = Thread { size: size_of::<Thread>() as u32, usage: 0, id: 0, process: 0, rest: [0; 3] };
    let mut threads = 0;
    // SAFETY: the structures are those of the documentation.
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size);
        let snapshot = CreateToolhelp32Snapshot(4, 0);
        let mut more = Thread32First(snapshot, &mut thread);
        while more != 0 {
            threads += u32::from(thread.process == GetCurrentProcessId());
            more = Thread32Next(snapshot, &mut thread);
        }
        CloseHandle(snapshot);
    }
    format!("{} MiB private, {threads} threads", counters.sizes[8] >> 20)
}

#[cfg(not(windows))]
fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let get = |name: &str| status.lines().find(|line| line.starts_with(name)).unwrap().to_owned();
    format!("{} {}", get("RssAnon"), get("Threads"))
}

/// Opens all files at once, as pages with several videos do.
fn weigh(files: &[String]) {
    println!("  at first: {}", memory());
    let players: Vec<_> = files
        .iter()
        .map(|file| {
            let data = std::fs::read(file).unwrap();
            let screen: Arc<Mutex<dyn VideoFrameRenderer>> = Arc::new(Mutex::new(Screen::default()));
            let callback = GenericCallback::new(|_| {}).unwrap();
            let player = MediaPlayer::new(None, None::<Arc<MediaSource>>, callback, Some(screen));
            let _ = player.set_mute(true);
            let _ = player.set_input_size(data.len() as u64);
            let _ = player.push_data(data);
            let _ = player.end_of_stream();
            player
        })
        .collect();
    let wait = |name: &str, time| {
        std::thread::sleep(Duration::from_millis(time));
        println!("  {name}: {}", memory());
    };
    wait("first pictures", 800);
    wait("3 s later", 2500);
    players.iter().for_each(|player| drop(player.play()));
    wait("playing", 2500);
    wait("4 s after the end", 7000);
    drop(players);
    wait("closed", 1000);
}

struct Print;

impl log::Log for Print {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("sanderling_media")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            println!("  {}", record.args());
        }
    }

    fn flush(&self) {}
}

fn main() {
    log::set_logger(&Print).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let mut files: Vec<String> = std::env::args().skip(1).collect();
    let sound = files.first().is_some_and(|first| first == "--sound");
    let steps = files.first().is_some_and(|first| first == "--steps");
    let weighs = files.first().is_some_and(|first| first == "--memory");
    if sound || steps || weighs {
        files.remove(0);
    }
    for kind in [
        "video/mp4; codecs=\"avc1.640028\"",
        "audio/mp4; codecs=\"mp4a.40.2\"",
        "video/webm; codecs=\"vp9\"",
        "video/webm; codecs=\"vp8\"",
        "video/mp4; codecs=\"av01.0.08M.08\"",
        "audio/webm; codecs=\"opus\"",
        "audio/mpeg",
    ] {
        println!("{kind}: {:?}", Type::parse(kind).support());
    }
    if weighs {
        return weigh(&files);
    }
    for file in files {
        println!("{file}");
        play(Path::new(&file), sound, steps);
    }
}
