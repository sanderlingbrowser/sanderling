//! What drawing costs, for finding out why a page is slow.
//!
//! With the environment variable `SANDERLING_WEBGL_STATS` set to the name of a file, one line of
//! JSON is added to it for each second in which there were frames. Nothing about pages is in it.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Something that happens often and takes time.
pub struct Work {
    count: AtomicU64,
    nanoseconds: AtomicU64,
    longest: AtomicU64,
}

impl Work {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            nanoseconds: AtomicU64::new(0),
            longest: AtomicU64::new(0),
        }
    }

    /// Does it, and takes the time if somebody wants to know.
    pub fn time<T>(&self, work: impl FnOnce() -> T) -> T {
        if file().is_none() {
            return work();
        }
        let started = Instant::now();
        let result = work();
        let took = started.elapsed().as_nanos() as u64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.nanoseconds.fetch_add(took, Ordering::Relaxed);
        self.longest.fetch_max(took, Ordering::Relaxed);
        result
    }

    /// The count, and the sum and the longest in milliseconds. Starts from zero again.
    fn take(&self) -> String {
        let count = self.count.swap(0, Ordering::Relaxed);
        let sum = self.nanoseconds.swap(0, Ordering::Relaxed) as f64 / 1e6;
        let longest = self.longest.swap(0, Ordering::Relaxed) as f64 / 1e6;
        format!("[{count},{sum:.1},{longest:.1}]")
    }
}

/// Commands from pages, everything below included.
pub static COMMANDS: Work = Work::new();
/// Pipelines that a draw had to make, with the translation for the driver.
pub static PIPELINES: Work = Work::new();
/// Pipelines that were prepared before a draw needed them, and how long it still had to wait.
pub static FORESEEN: Work = Work::new();
/// Shaders and programs of pages.
pub static SHADERS: Work = Work::new();
/// Sending commands to the graphics card.
pub static SUBMITS: Work = Work::new();
/// Waiting for the graphics card to finish a picture, on another thread.
pub static PICTURES: Work = Work::new();
/// Waiting because too many uploads are on their way.
pub static UPLOAD_STOPS: Work = Work::new();
/// Bytes that were uploaded.
pub static UPLOADED: AtomicU64 = AtomicU64::new(0);

/// Pictures of pages that the window got, with animations of any kind. A page can draw more or
/// fewer than are shown.
pub static SHOWN: Shown = Shown(Mutex::new((None, Vec::new())));

/// When the last one was, and the time between them in milliseconds.
pub struct Shown(Mutex<(Option<Instant>, Vec<f64>)>);

impl Shown {
    pub fn count(&self) {
        if file().is_none() {
            return;
        }
        let now = Instant::now();
        let (last, pauses) = &mut *self.0.lock().unwrap();
        if let Some(last) = last.replace(now) {
            pauses.push((now - last).as_secs_f64() * 1e3);
        }
    }

    /// The count, and the median and the longest time between two. Starts from zero again.
    fn take(&self) -> String {
        let mut pauses = std::mem::take(&mut self.0.lock().unwrap().1);
        pauses.sort_by(f64::total_cmp);
        let median = pauses.get(pauses.len() / 2).unwrap_or(&0.0);
        let longest = pauses.last().unwrap_or(&0.0);
        format!("[{},{median:.1},{longest:.1}]", pauses.len())
    }
}

fn file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("SANDERLING_WEBGL_STATS").map(PathBuf::from))
        .as_ref()
}

/// Counts frames, and writes a line now and then.
#[derive(Default)]
pub struct Frames {
    started: Option<Instant>,
    last: Option<Instant>,
    /// The time between frames, in milliseconds.
    pauses: Vec<f64>,
}

impl Frames {
    pub fn count(&mut self, device: &wgpu::Device) {
        let Some(path) = file() else { return };
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.pauses.push((now - last).as_secs_f64() * 1e3);
        }
        let started = *self.started.get_or_insert(now);
        if now - started < Duration::from_secs(1) || self.pauses.is_empty() {
            return;
        }
        let mut pauses = std::mem::take(&mut self.pauses);
        pauses.sort_by(f64::total_cmp);
        let frames = pauses.len();
        let median = pauses[frames / 2];
        let longest = pauses[frames - 1];
        let seconds = (now - started).as_secs_f64();
        self.started = Some(now);
        let (used, reserved) = device.generate_allocator_report().map_or((0, 0), |report| {
            (report.total_allocated_bytes, report.total_reserved_bytes)
        });
        let line = format!(
            concat!(
                "{{\"seconds\":{:.2},\"frames\":{},\"median_ms\":{:.1},\"longest_ms\":{:.1},",
                "\"shown\":{},",
                "\"commands\":{},\"pipelines\":{},\"foreseen\":{},\"shaders\":{},\"submits\":{},",
                "\"pictures\":{},\"upload_stops\":{},\"uploaded_mb\":{:.1},",
                "\"used_mb\":{},\"reserved_mb\":{}}}"
            ),
            seconds,
            frames,
            median,
            longest,
            SHOWN.take(),
            COMMANDS.take(),
            PIPELINES.take(),
            FORESEEN.take(),
            SHADERS.take(),
            SUBMITS.take(),
            PICTURES.take(),
            UPLOAD_STOPS.take(),
            UPLOADED.swap(0, Ordering::Relaxed) as f64 / f64::from(1 << 20),
            used >> 20,
            reserved >> 20,
        );
        let written = File::options()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            log::error!("could not write {}: {error}", path.display());
        }
    }
}
