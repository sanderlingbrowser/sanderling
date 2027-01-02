//! One place in the browser that makes figures: everybody who wants some shares the download, the
//! rules, and the processors.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use sanderling_policy::{HUMANS, Kind, No, Use, cast, check, names_creature, refuse};

use crate::files::{Fetch, Files, size};
use crate::{Figure, Imagination, Trouble};

/// The models take half a gigabyte of memory, so they go when nobody has asked for so long.
const KEEP: Duration = Duration::from_secs(45);
/// So much has to be free before they are opened. Without any left, the whole browser would end.
const ROOM: u64 = 1500 << 20;
/// When the wish names an animal, only what is clearly a human is refused, see
/// [`Imagination::figure`]. A dog in a uniform can look a bit like one.
const CREATURE: f32 = 3.0;
/// More wishes than this cannot wait.
const MOST_ORDERS: usize = 8;
const MOST_FIGURES: u32 = 6;

const FULL: &str =
    "There is too little free memory for it right now. Close a few tabs or programs and try again.";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// The models have to be fetched first, which only the user can decide. Maybe with a reason
    /// why it did not work the last time.
    Missing { bytes: u64, trouble: Option<String> },
    Downloading { done: u64, total: u64 },
    Ready,
}

/// What has come of an order so far.
#[derive(Clone, Default)]
pub struct Made {
    /// Each is there as soon as it is done.
    pub figures: Vec<Arc<Figure>>,
    /// Of the one that is being made, from 0 to 1.
    pub progress: f32,
    /// Nothing more comes.
    pub is_over: bool,
    /// If nothing came of it.
    pub trouble: Option<Say>,
}

/// Something for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Say {
    /// A friendly sentence.
    pub text: String,
    /// Another wish to offer with one press.
    pub idea: Option<String>,
}

impl From<No> for Say {
    fn from(no: No) -> Say {
        Say { text: no.say, idea: no.idea }
    }
}

impl From<&str> for Say {
    fn from(text: &str) -> Say {
        Say { text: text.into(), idea: None }
    }
}

struct Job {
    wish: String,
    /// The same with animals in the parts of humans.
    drawn: String,
    /// See [`Imagination::figure`].
    most_human: f32,
    seed: u64,
    count: u32,
    made: Mutex<Made>,
    /// Nobody wants it any more.
    stop: AtomicBool,
}

/// Dropping it ends the work on it.
pub struct Order(Arc<Job>);

impl Order {
    pub fn made(&self) -> Made {
        lock(&self.0.made).clone()
    }
}

impl Drop for Order {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Inner {
    jobs: VecDeque<Arc<Job>>,
    has_worker: bool,
    /// Bytes that are there, and the number of the download.
    download: Option<(u64, u64)>,
    downloads: u64,
    trouble: Option<String>,
}

struct Shared {
    files: Files,
    fetch: Fetch,
    memory: fn() -> Option<u64>,
    changed: Box<dyn Fn() + Send + Sync>,
    inner: Mutex<Inner>,
    news: Condvar,
}

pub struct Studio(Arc<Shared>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Studio {
    /// The models are kept in `folder`. `changed` is called on other threads and should only wake
    /// those who look at [`Studio::state`] and [`Order::made`].
    /// `memory` says how much is free, if the system says so.
    pub fn new(
        folder: PathBuf,
        fetch: Fetch,
        memory: fn() -> Option<u64>,
        changed: Box<dyn Fn() + Send + Sync>,
    ) -> Studio {
        Studio(Arc::new(Shared {
            files: Files(folder),
            fetch,
            memory,
            changed,
            inner: Mutex::default(),
            news: Condvar::new(),
        }))
    }

    pub fn state(&self) -> State {
        let inner = lock(&self.0.inner);
        match inner.download {
            Some((done, _)) => State::Downloading { done, total: size() },
            None if self.0.files.are_there() => State::Ready,
            None => State::Missing { bytes: self.0.files.missing(), trouble: inner.trouble.clone() },
        }
    }

    /// Call this only when the user has agreed.
    pub fn download(&self) {
        let number = {
            let mut inner = lock(&self.0.inner);
            if inner.download.is_some() || self.0.files.are_there() {
                return;
            }
            inner.downloads += 1;
            inner.trouble = None;
            inner.download = Some((0, inner.downloads));
            inner.downloads
        };
        let shared = self.0.clone();
        let is_wanted = move |inner: &Inner| inner.download.is_some_and(|(_, n)| n == number);
        let started = thread::Builder::new().name("AvatarDownload".into()).spawn(move || {
            let result = shared.files.fetch(&shared.fetch, &|done| {
                // A hundred steps are enough for anybody who watches.
                let done = done * 100 / size() * size() / 100;
                let mut inner = lock(&shared.inner);
                if !is_wanted(&inner) {
                    return false;
                }
                let is_news = inner.download != Some((done, number));
                inner.download = Some((done, number));
                drop(inner);
                if is_news {
                    (shared.changed)();
                }
                true
            });
            let mut inner = lock(&shared.inner);
            if is_wanted(&inner) {
                inner.download = None;
                inner.trouble = result.err();
            }
            drop(inner);
            (shared.changed)();
        });
        if started.is_err() {
            let mut inner = lock(&self.0.inner);
            inner.download = None;
            inner.trouble = Some("The download could not start.".into());
        }
        (self.0.changed)();
    }

    /// What is there stays, for the next time.
    pub fn stop_download(&self) {
        lock(&self.0.inner).download = None;
        (self.0.changed)();
    }

    /// Makes so many figures of a wish, one after the other. Each seed gives another one: count on
    /// from the last one for more. An error is a friendly sentence for the user.
    pub fn order(&self, wish: &str, used: Use, seed: u64, count: u32) -> Result<Order, Say> {
        check(wish, used)?;
        if wish.trim().is_empty() {
            return Err("Say what it should be, such as a fox wearing headphones.".into());
        }
        if !self.0.files.are_there() {
            return Err("The models are not there yet.".into());
        }
        let drawn = cast(wish, used);
        let most_human = match used {
            Use::Avatar if !HUMANS => if names_creature(&drawn) { CREATURE } else { 0.0 },
            _ => f32::INFINITY,
        };
        let job = Arc::new(Job {
            wish: wish.to_string(),
            drawn,
            most_human,
            seed,
            count: count.clamp(1, MOST_FIGURES),
            made: Mutex::default(),
            stop: AtomicBool::new(false),
        });
        let mut inner = lock(&self.0.inner);
        inner.jobs.retain(|job| !job.stop.load(Ordering::Relaxed));
        if inner.jobs.len() >= MOST_ORDERS {
            return Err("Too many wishes are waiting already.".into());
        }
        if !inner.has_worker {
            let shared = self.0.clone();
            let started =
                thread::Builder::new().name("Imagination".into()).spawn(move || work(&shared));
            started.map_err(|_| "It could not start. Please try again.")?;
            inner.has_worker = true;
        }
        inner.jobs.push_back(job.clone());
        drop(inner);
        self.0.news.notify_one();
        Ok(Order(job))
    }
}

fn work(shared: &Shared) {
    let mut models = None;
    loop {
        let job = {
            let inner = lock(&shared.inner);
            let wait = |inner: &mut Inner| inner.jobs.is_empty();
            let waited = shared.news.wait_timeout_while(inner, KEEP, wait);
            let mut inner = waited.unwrap_or_else(PoisonError::into_inner).0;
            let Some(job) = inner.jobs.pop_front() else {
                inner.has_worker = false;
                return;
            };
            job
        };
        if models.is_none() {
            if (shared.memory)().is_some_and(|free| free < ROOM) {
                let mut made = lock(&job.made);
                made.is_over = true;
                made.trouble = Some(FULL.into());
                drop(made);
                (shared.changed)();
                continue;
            }
            models = Imagination::open(&shared.files.0).ok();
        }
        // A fault in the sums must not leave others waiting for ever.
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &models {
            Some(models) => fulfil(shared, models, &job),
            None => Some(Trouble::Files),
        }));
        let trouble = match done {
            Ok(trouble) => trouble,
            Err(_) => Some(Trouble::Files),
        };
        let say = match trouble {
            None | Some(Trouble::Stopped) => None,
            Some(Trouble::NotThis) => Some(refuse(&job.wish, Kind::Adult).into()),
            Some(Trouble::Human) => Some(refuse(&job.wish, Kind::Human).into()),
            Some(Trouble::Nothing) => {
                Some("That one didn't work out. Try it again, or in other words.".into())
            },
            Some(Trouble::Files) => {
                models = None;
                shared.files.mend();
                Some("Something is wrong with the models. Please try again.".into())
            },
        };
        let mut made = lock(&job.made);
        made.is_over = true;
        // Those that are there are worth more than a complaint.
        made.trouble = say.filter(|_| made.figures.is_empty());
        drop(made);
        (shared.changed)();
    }
}

/// Goes on if one of them fails, and says what was wrong with the last one that did.
fn fulfil(shared: &Shared, models: &Imagination, job: &Job) -> Option<Trouble> {
    let mut trouble = None;
    for i in 0..job.count as u64 {
        let seed = job.seed.wrapping_add(i);
        let made = models.figure(&job.drawn, seed, job.most_human, &job.stop, |progress| {
            lock(&job.made).progress = progress;
            (shared.changed)();
        });
        match made {
            Ok(figure) => lock(&job.made).figures.push(Arc::new(figure)),
            Err(Trouble::Stopped) => return Some(Trouble::Stopped),
            Err(other) => trouble = Some(other),
        }
        lock(&job.made).progress = 0.0;
        (shared.changed)();
    }
    trouble
}

#[cfg(test)]
mod tests {
    use super::*;

    fn studio() -> Studio {
        let folder = std::env::temp_dir().join("sanderling-no-such-folder");
        Studio::new(folder, Box::new(|_, _, _| None), || None, Box::new(|| ()))
    }

    #[test]
    fn asks_the_rules_first() {
        let studio = studio();
        let no = |wish| studio.order(wish, Use::Avatar, 0, 3).err().unwrap();
        assert!(no("a naked lady").text.starts_with("I can't draw that one"));
        assert!(no("  ").text.starts_with("Say what"));
        assert_eq!(no("a fox"), "The models are not there yet.".into());
    }

    #[test]
    fn says_what_is_missing() {
        let studio = studio();
        assert_eq!(studio.state(), State::Missing { bytes: size(), trouble: None });
        studio.stop_download();
        assert!(matches!(studio.state(), State::Missing { .. }));
    }

    #[test]
    fn does_not_take_the_last_memory() {
        let folder = std::env::temp_dir().join(format!("sanderling-studio-{}", std::process::id()));
        Files(folder.clone()).pretend();
        let none: Fetch = Box::new(|_, _, _| None);
        let studio = Studio::new(folder.clone(), none, || Some(ROOM - 1), Box::new(|| ()));
        let order = studio.order("a fox", Use::Avatar, 1, 3).unwrap();
        while !order.made().is_over {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(order.made().trouble, Some(FULL.into()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// With the real models: SANDERLING_TEST_MODELS=folder cargo test --release -- --ignored
    #[test]
    #[ignore]
    fn makes_figures_and_stops() {
        let folder = std::env::var("SANDERLING_TEST_MODELS").unwrap().into();
        let studio = Studio::new(folder, Box::new(|_, _, _| None), || None, Box::new(|| ()));
        assert_eq!(studio.state(), State::Ready);
        let dropped = studio.order("a red car", Use::Avatar, 1, 3).unwrap();
        thread::sleep(Duration::from_secs(1));
        drop(dropped);
        let order = studio.order("a fox wearing headphones", Use::Avatar, 1, 2).unwrap();
        let start = std::time::Instant::now();
        while !order.made().is_over {
            thread::sleep(Duration::from_millis(50));
        }
        let made = order.made();
        assert!(made.trouble.is_none() && made.figures.len() == 2, "{:?}", made.trouble);
        assert_ne!(made.figures[0], made.figures[1]);
        assert!(made.figures[0].sculpture().is_some());
        assert!(start.elapsed() < Duration::from_secs(150));
    }
}
