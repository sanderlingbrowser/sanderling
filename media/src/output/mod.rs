//! Where the sound goes.

#[cfg(not(any(windows, target_os = "macos")))]
mod alsa;
#[cfg(target_os = "macos")]
mod coreaudio;
#[cfg(not(any(windows, target_os = "macos")))]
mod pulse;
#[cfg(windows)]
mod wasapi;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use servo_base::id::{PipelineId, WebViewId};
use servo_media::audio::sink::Speaker;

use crate::remote;

/// Takes two channels of `f32`.
pub trait Output {
    /// How many frames can be written now.
    fn room(&mut self) -> Result<usize, Lost>;
    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost>;
    /// How long it takes until what is written now is heard.
    fn delay(&mut self) -> Duration;
    fn start(&mut self);
    fn stop(&mut self);
    /// Drops what has not been heard.
    fn clear(&mut self);
}

/// The device is gone, for example because headphones were unplugged.
#[derive(Debug)]
pub struct Lost;

/// How much is written ahead.
pub const BUFFER: Duration = Duration::from_millis(200);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which speaker something is to come from. It can change while it plays.
#[derive(Clone, Default)]
pub struct Choice(Arc<Mutex<Speaker>>);

impl Choice {
    pub fn set(&self, speaker: Speaker) {
        *lock(&self.0) = speaker;
    }

    fn get(&self) -> Speaker {
        lock(&self.0).clone()
    }
}

/// For the sound of this page, if it is known. It is [`Lost`] when the choice changes.
pub fn open(rate: u32, page: Option<PipelineId>, choice: &Choice) -> Box<dyn Output> {
    let speaker = choice.get();
    let name = match &speaker {
        Speaker::Named(name) => Some(name.clone()),
        Speaker::Default | Speaker::Nobody => None,
    };
    let output = match remote::host() {
        _ if speaker == Speaker::Nobody => Box::new(Silent::new(rate)),
        Some(host) => host.output(rate, page, name).unwrap_or_else(|| Box::new(Silent::new(rate))),
        None => open_here(rate, name.and_then(|name| device_of(None, &name))),
    };
    Box::new(Chosen { output, speaker, choice: choice.clone() })
}

struct Chosen {
    output: Box<dyn Output>,
    speaker: Speaker,
    choice: Choice,
}

impl Output for Chosen {
    fn room(&mut self) -> Result<usize, Lost> {
        if *lock(&self.choice.0) != self.speaker {
            return Err(Lost);
        }
        self.output.room()
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        self.output.write(frames)
    }

    fn delay(&mut self) -> Duration {
        self.output.delay()
    }

    fn start(&mut self) {
        self.output.start();
    }

    fn stop(&mut self) {
        self.output.stop();
    }

    fn clear(&mut self) {
        self.output.clear();
    }
}

/// How many speakers are known at a time, for all tabs together.
const MOST_KNOWN: usize = 4096;

struct Known {
    tab: WebViewId,
    /// What pages call it. Each site has its own names, which no other can guess.
    name: String,
    /// What the system calls it.
    device: String,
}

static KNOWN: Mutex<VecDeque<Known>> = Mutex::new(VecDeque::new());

/// The browser has told a page in this tab about its speakers, as pairs of the page's name and the
/// system's. Only these can play its sound.
pub fn allow_speakers(tab: WebViewId, speakers: impl IntoIterator<Item = (String, String)>) {
    let mut known = lock(&KNOWN);
    for (name, device) in speakers {
        known.retain(|old| old.tab != tab || old.name != name);
        if known.len() >= MOST_KNOWN {
            known.pop_front();
        }
        known.push_back(Known { tab, name, device });
    }
}

/// The tab is gone.
pub fn forget_speakers(tab: WebViewId) {
    lock(&KNOWN).retain(|known| known.tab != tab);
}

/// What the system calls it. Without a tab, as in tests with one process, any tab will do.
pub(crate) fn device_of(tab: Option<WebViewId>, name: &str) -> Option<String> {
    let known = lock(&KNOWN);
    let found = known.iter().find(|known| known.name == name && tab.is_none_or(|tab| known.tab == tab));
    found.map(|known| known.device.clone())
}

/// Gets the frames that are played, and how long it takes until the first of them is heard.
type Heard = Box<dyn FnMut(&[[f32; 2]], Duration)>;

struct Listening {
    is_on: fn() -> bool,
    start: fn(u32) -> Heard,
}

static LISTENING: OnceLock<Listening> = OnceLock::new();

/// Lets someone hear all that this process plays from now on, as long as `is_on`. `start` is called
/// for each output with its rate. This is for taking the echo out of microphones.
pub fn listen_to_outputs(is_on: fn() -> bool, start: fn(u32) -> Heard) {
    let _ = LISTENING.set(Listening { is_on, start });
}

/// The same in this process, for a device by the system's name for it, or the default one.
pub fn open_here(rate: u32, device: Option<String>) -> Box<dyn Output> {
    let output = open_device(rate, device.as_deref());
    match LISTENING.get() {
        Some(listening) => {
            Box::new(Overheard { output, is_on: listening.is_on, heard: (listening.start)(rate) })
        },
        None => output,
    }
}

struct Overheard {
    output: Box<dyn Output>,
    is_on: fn() -> bool,
    heard: Heard,
}

impl Output for Overheard {
    fn room(&mut self) -> Result<usize, Lost> {
        self.output.room()
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        // Asking for the delay costs a call of the system.
        let delay = (self.is_on)().then(|| self.output.delay());
        self.output.write(frames)?;
        if let Some(delay) = delay {
            (self.heard)(frames, delay);
        }
        Ok(())
    }

    fn delay(&mut self) -> Duration {
        self.output.delay()
    }

    fn start(&mut self) {
        self.output.start();
    }

    fn stop(&mut self) {
        self.output.stop();
    }

    fn clear(&mut self) {
        self.output.clear();
    }
}

/// If the device that is wanted is gone, this takes the default one.
fn open_device(rate: u32, device: Option<&str>) -> Box<dyn Output> {
    if device.is_some()
        && let Some(output) = try_device(rate, device)
    {
        return output;
    }
    try_device(rate, None).unwrap_or_else(|| Box::new(Silent::new(rate)))
}

fn try_device(rate: u32, device: Option<&str>) -> Option<Box<dyn Output>> {
    #[cfg(windows)]
    return wasapi::open(rate, device).map(|output| Box::new(output) as _);
    #[cfg(target_os = "macos")]
    return coreaudio::open(rate, device).map(|output| Box::new(output) as _);
    #[cfg(not(any(windows, target_os = "macos")))]
    match pulse::open(rate, device) {
        Ok(output) => Some(Box::new(output)),
        // ALSA would only lead to the same server, and waits for it for ever.
        Err(pulse::Missing::Device) => None,
        Err(pulse::Missing::Server) => alsa::open(rate, device).map(|output| Box::new(output) as _),
    }
}

/// Takes sound at the right speed, for computers without a device for it.
struct Silent {
    rate: u32,
    /// Frames that are left, counted at a time.
    left: f64,
    counted: Instant,
    running: bool,
}

impl Silent {
    fn new(rate: u32) -> Self {
        Self { rate, left: 0.0, counted: Instant::now(), running: false }
    }

    fn count(&mut self) -> f64 {
        let now = Instant::now();
        if self.running {
            let played = (now - self.counted).as_secs_f64() * f64::from(self.rate);
            self.left = (self.left - played).max(0.0);
        }
        self.counted = now;
        self.left
    }
}

impl Output for Silent {
    fn room(&mut self) -> Result<usize, Lost> {
        let size = BUFFER.as_secs_f64() * f64::from(self.rate);
        Ok((size - self.count()).max(0.0) as usize)
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        self.count();
        self.left += frames.len() as f64;
        Ok(())
    }

    fn delay(&mut self) -> Duration {
        Duration::from_secs_f64(self.count() / f64::from(self.rate))
    }

    fn start(&mut self) {
        self.count();
        self.running = true;
    }

    fn stop(&mut self) {
        self.count();
        self.running = false;
    }

    fn clear(&mut self) {
        self.left = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::thread::sleep;

    use super::*;
    use crate::timer::Precise;

    #[test]
    fn speakers() {
        let tab = |number| {
            use servo_base::id::{BrowsingContextId, Index, PainterId, PipelineNamespaceId};
            let index = Index::new(number).unwrap();
            let browsing_context_id =
                BrowsingContextId { namespace_id: PipelineNamespaceId(77), index };
            WebViewId::mock_for_testing(browsing_context_id)
        };
        let (first, second) = (tab(1), tab(2));
        allow_speakers(first, [("name".to_owned(), "headphones".to_owned())]);
        assert_eq!(device_of(Some(first), "name").as_deref(), Some("headphones"));
        // A page cannot use what another tab has been told, or the system's own names.
        assert_eq!(device_of(Some(second), "name"), None);
        assert_eq!(device_of(Some(first), "headphones"), None);
        forget_speakers(first);
        assert_eq!(device_of(Some(first), "name"), None);

        let choice = Choice::default();
        choice.set(Speaker::Nobody);
        let mut output = open(1000, None, &choice);
        assert!(output.room().unwrap() > 0);
        choice.set(Speaker::Default);
        assert!(output.room().is_err());
    }

    #[test]
    fn overheard() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static IS_ON: AtomicBool = AtomicBool::new(false);
        static HEARD: Mutex<Vec<(usize, Duration)>> = Mutex::new(Vec::new());
        let mut output = Overheard {
            output: Box::new(Silent::new(1000)),
            is_on: || IS_ON.load(Ordering::Relaxed),
            heard: Box::new(|frames, delay| HEARD.lock().unwrap().push((frames.len(), delay))),
        };
        output.write(&[[0.0; 2]; 50]).unwrap();
        IS_ON.store(true, Ordering::Relaxed);
        output.write(&[[0.0; 2]; 70]).unwrap();
        assert_eq!(*HEARD.lock().unwrap(), [(70, Duration::from_millis(50))]);
        assert_eq!(output.delay(), Duration::from_millis(120));
    }

    /// With the device of this computer, or none. It plays silence.
    /// Says how punctual this computer is, for reading the results of other tests:
    /// `cargo test --release -p sanderling-media --lib timings -- --ignored --nocapture`
    #[test]
    #[ignore = "only prints"]
    fn timings() {
        let waits = |name: &str| {
            for wanted in [10, 13, 40, 200] {
                let (lock, never) = (Mutex::new(()), Condvar::new());
                let mut times: Vec<f64> = (0..2000 / wanted)
                    .map(|_| {
                        let start = Instant::now();
                        drop(never.wait_timeout(lock.lock().unwrap(), Duration::from_millis(wanted)));
                        start.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                let (middle, most) = (times[times.len() / 2], times[times.len() - 1]);
                println!("{name}, {wanted} ms: mostly {middle:.1}, at most {most:.1}");
            }
        };
        waits("waits as usual");
        let _precise = Precise::new();
        waits("precise waits");

        const RATE: u32 = 48_000;
        for name in ["first", "second"] {
            let start = Instant::now();
            let mut output = open(RATE, None, &Choice::default());
            println!("{name} device opened after {:?}", start.elapsed());
            let room = output.room().unwrap();
            output.write(&vec![[0.0; 2]; room]).unwrap();
            let start = Instant::now();
            output.start();
            let mut before = output.room().unwrap();
            let mut taken = Vec::new();
            while start.elapsed() < Duration::from_millis(1500) {
                let room = output.room().unwrap();
                if room != before {
                    let delay = output.delay().as_secs_f64() * 1000.0;
                    let time = start.elapsed().as_secs_f64() * 1000.0;
                    taken.push(format!("{time:.0}: {} ({delay:.0})", room as i64 - before as i64));
                }
                before = room;
                // Keeps it going for a while.
                if room > RATE as usize / 10 && start.elapsed() < Duration::from_millis(1200) {
                    output.write(&vec![[0.0; 2]; room]).unwrap();
                    before = output.room().unwrap();
                }
                sleep(Duration::from_millis(1));
            }
            println!("ms: frames taken (delay in ms), of {}: {}", taken.len(), taken[..taken.len().min(60)].join(", "));
        }
    }

    #[test]
    fn goes_at_the_right_speed() {
        const RATE: u32 = 48_000;
        let mut output = open(RATE, None, &Choice::default());
        let mut written = 0;
        let mut started = None;
        while started.is_none_or(|start: Instant| start.elapsed() < Duration::from_millis(1500)) {
            let room = output.room().unwrap();
            output.write(&vec![[0.0; 2]; room]).unwrap();
            written += room;
            if started.is_none() {
                output.start();
                started = Some(Instant::now());
            }
            sleep(Duration::from_millis(20));
        }
        let heard = written as f64 / f64::from(RATE) - output.delay().as_secs_f64();
        let time = started.unwrap().elapsed().as_secs_f64();
        assert!((heard - time).abs() < 0.3, "{heard} s of sound in {time} s");

        output.stop();
        sleep(Duration::from_millis(100));
        let delay = output.delay();
        sleep(Duration::from_millis(300));
        let later = output.delay();
        assert!(delay.abs_diff(later) < Duration::from_millis(50), "{delay:?}, then {later:?}");
        output.clear();
        sleep(Duration::from_millis(100));
        assert!(output.room().unwrap() > RATE as usize / 10);
    }
}
