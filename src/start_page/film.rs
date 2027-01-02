//! Has the scene traced with the light of a film, on a thread of its own, see `mood::film`.
//!
//! The first picture is there early, with some noise, and better ones follow. The scene after it is
//! made ahead, so that "Another scene" is there at once. Then the card is left alone.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sanderling_film::{Studio, Take};
use servo::EventLoopWaker;

use crate::{browser, mood, updates};

/// The most pixels. Larger windows enlarge it.
const PIXELS: f64 = 1_600_000.0;
/// How long a picture may take with everything, and how good it has to be to end before.
const MOST_TIME: Duration = Duration::from_secs(15);
const ENOUGH: u32 = 400;
/// The card works for this long at a time. Then it is free for the page, or everything would
/// stutter.
const PORTION: Duration = Duration::from_millis(7);
const PAUSE: Duration = Duration::from_millis(3);
/// When the picture so far is shown, in seconds after the scene is made.
const SHOWN_AFTER: [f32; 4] = [0.7, 2.0, 5.0, 9.0];
/// Not before this many looks at every pixel.
const LEAST: u32 = 6;
/// The first picture has this part of the pixels, because a slow scene would be long in coming.
const FIRST: f64 = 0.25;
/// Where the large one is as far within this time, there is no small one.
const SOON: f64 = 1.5;
/// So many looks the large one should get in the time that is left. Otherwise it is a smaller one.
const GOOD: f64 = 14.0;
/// So many finished pictures are kept, of the scene that is there and of the next one.
const KEPT: usize = 2;
/// Lets a test without a graphics card use it all the same, for a smaller picture.
const ON_PROCESSOR: &str = "SANDERLING_FILM_ON_PROCESSOR";
/// A file with the version of the browser that is there from the start of the card to the first
/// picture. A driver that takes the whole browser down leaves it there.
const MARK: &str = "film-starting";

static IS_MARKED: AtomicBool = AtomicBool::new(false);

struct Mark(PathBuf);

impl Mark {
    /// None if the card has ended this version of the browser before.
    fn set(folder: &Path, version: &str) -> Result<Option<Self>, std::io::Error> {
        let path = folder.join(MARK);
        if std::fs::read_to_string(&path).is_ok_and(|before| before == version) {
            return Ok(None);
        }
        std::fs::create_dir_all(folder)?;
        let mut file = std::fs::File::create(&path)?;
        file.write_all(version.as_bytes())?;
        // It has to be there even if the computer stops.
        file.sync_all()?;
        IS_MARKED.store(true, Ordering::Release);
        Ok(Some(Self(path)))
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        // Otherwise the browser was closed, which has taken it away.
        if IS_MARKED.swap(false, Ordering::AcqRel) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// The browser is being closed. That is no fault of the card.
pub fn close() {
    rest();
    if IS_MARKED.swap(false, Ordering::AcqRel)
        && let Ok(folder) = browser::shared_folder()
    {
        let _ = std::fs::remove_file(folder.join(MARK));
    }
}

pub struct Film {
    pub seed: u32,
    /// How much light it has seen: the looks at every 64 pixels. More is better.
    pub samples: u32,
    pub width: u32,
    pub height: u32,
    /// Four bytes for each, the top row first.
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Wish {
    look: mood::look::Look,
    seed: u32,
    month: u32,
    stage: mood::Stage,
    size: (u32, u32),
}

#[derive(Default)]
struct State {
    wishes: Vec<Wish>,
    films: VecDeque<Arc<Film>>,
    /// The scenes whose picture is as good as it gets.
    finished: VecDeque<u32>,
    waker: Option<Box<dyn EventLoopWaker>>,
    is_running: bool,
    /// Whether this computer cannot do it, or not fast enough.
    has_failed: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static NEWS: Condvar = Condvar::new();

struct Held(MutexGuard<'static, Option<State>>);

fn state() -> Held {
    let mut held = STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    held.get_or_insert_default();
    Held(held)
}

impl std::ops::Deref for Held {
    type Target = State;
    fn deref(&self) -> &State {
        self.0.as_ref().expect("made in `state`")
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut State {
        self.0.as_mut().expect("made in `state`")
    }
}

/// Says how the window learns of a new picture.
pub fn set_waker(waker: Box<dyn EventLoopWaker>) {
    state().waker = Some(waker);
}

/// Has these scenes traced, the first one first, and no others.
pub fn want<'a>(scenes: impl Iterator<Item = &'a mood::Scene>, (width, height): (f64, f64)) {
    let most = if std::env::var_os(ON_PROCESSOR).is_some() { PIXELS / 5.0 } else { PIXELS };
    let smaller = (most / (width * height)).sqrt().min(1.0);
    let size = ((width * smaller) as u32, (height * smaller) as u32);
    if size.0 < 64 || size.1 < 64 {
        return;
    }
    let mut state = state();
    if state.has_failed {
        return;
    }
    let wishes: Vec<Wish> = scenes
        .filter(|scene| scene.starts.is_none() && mood::film::can_show(&scene.look))
        .map(|scene| Wish {
            look: scene.look,
            seed: scene.seed,
            month: scene.month,
            stage: scene.stage,
            size,
        })
        .collect();
    let is_same = wishes
        .iter()
        .map(|wish| wish.seed)
        .eq(state.wishes.iter().map(|wish| wish.seed));
    if is_same {
        return;
    }
    state.wishes = wishes;
    if !state.is_running {
        state.is_running = true;
        let started = std::thread::Builder::new()
            .name("film".to_owned())
            .spawn(work);
        if let Err(error) = started {
            eprintln!("sanderling: the scene of the start page: {error}");
            state.has_failed = true;
        }
    }
    NEWS.notify_all();
}

/// Has no more traced until somebody wants it again. What is finished is kept.
pub fn rest() {
    if let Some(state) = STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_mut()
    {
        state.wishes.clear();
    }
}

/// A picture of this scene that is better than the one that is there.
pub fn newer(seed: u32, there: Option<(u32, u32)>) -> Option<Arc<Film>> {
    let state = state();
    let film = state.films.iter().find(|film| film.seed == seed)?;
    let is_better = there.is_none_or(|(shown, samples)| shown != seed || samples < film.samples);
    is_better.then(|| film.clone())
}

impl State {
    fn next(&self) -> Option<Wish> {
        self.wishes
            .iter()
            .find(|wish| !self.finished.contains(&wish.seed))
            .copied()
    }

    fn is_wanted(&self, seed: u32) -> bool {
        self.next().is_some_and(|wish| wish.seed == seed)
    }
}

fn work() {
    loop {
        let mut held = state();
        while held.next().is_none() {
            held = Held(
                NEWS.wait(held.0)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
        }
        drop(held);
        // The card's memory is only used while there is something to do.
        if let Err(error) = trace_all() {
            eprintln!("sanderling: the scene of the start page: {error}");
            let mut state = state();
            state.has_failed = true;
            state.is_running = false;
            return;
        }
        // Nothing else gives back what this thread has freed while it waits.
        servo_allocator::release_memory();
    }
}

fn trace_all() -> Result<(), String> {
    let folder = browser::shared_folder().map_err(|error| error.to_string())?;
    let version = updates::release().unwrap_or(env!("CARGO_PKG_VERSION"));
    let mark =
        Mark::set(&folder, version).map_err(|error| format!("{}: {error}", folder.display()))?;
    let mut mark = Some(mark.ok_or("the graphics card has ended the browser before")?);
    let studio = Studio::new().map_err(|error| error.0)?;
    if studio.software && std::env::var_os(ON_PROCESSOR).is_none() {
        return Err(format!("{} is no graphics card", studio.card));
    }
    loop {
        // Not as the head of a `while let`, which would keep the state locked all the while.
        let Some(wish) = state().next() else {
            return Ok(());
        };
        let begun = Instant::now();
        let scene = mood::film::scene(&wish.look, wish.seed, wish.month, wish.stage);
        let (width, height) = sized(wish.size, FIRST);
        let mut take = studio
            .start(scene, width, height)
            .map_err(|error| error.0)?;
        // That was hundreds of megabytes, many of them from threads that have ended.
        servo_allocator::release_memory();
        let started = Instant::now();
        let (mut shown, mut is_first) = (0, true);
        loop {
            let portion = Instant::now();
            take.portion(PORTION).map_err(|error| error.0)?;
            let worked = portion.elapsed();
            let (passed, samples) = (started.elapsed(), take.samples());
            if !state().is_wanted(wish.seed) {
                break;
            }
            if is_first && (samples == 1 || samples >= LEAST) {
                // What one look at the large picture will take.
                let look = passed.as_secs_f64() / f64::from(samples) / FIRST;
                let left = MOST_TIME.saturating_sub(begun.elapsed()).as_secs_f64();
                let part = part(look, left);
                if samples >= LEAST || part == 1.0 && look * f64::from(LEAST) < SOON {
                    is_first = false;
                    if samples >= LEAST {
                        shown += 1;
                        hand_over(&take, wish.seed, false)?;
                        // The large one is what a weak driver falls over.
                        if part <= FIRST {
                            mark = None;
                        }
                    }
                    if part > FIRST {
                        let (width, height) = sized(wish.size, part);
                        take = take.resized(width, height).map_err(|error| error.0)?;
                    }
                    continue;
                }
            }
            let is_late = begun.elapsed() > MOST_TIME;
            if is_late && samples < LEAST && shown > 0 {
                // The small one has to do.
                finish(&mut state(), wish.seed);
                mark = None;
                break;
            }
            let is_done = samples >= LEAST && (is_late || samples >= ENOUGH);
            let is_due = SHOWN_AFTER
                .get(shown)
                .is_some_and(|after| passed.as_secs_f32() > *after);
            if is_done || samples >= LEAST && is_due {
                shown += 1;
                hand_over(&take, wish.seed, is_done)?;
                // It can do it.
                mark = None;
            }
            if is_done {
                break;
            }
            // After little work a short one, or a slow scene would wait more than it works.
            std::thread::sleep(PAUSE.min(worked.mul_f32(0.4)));
        }
    }
}

/// The part of all pixels that the picture after the first one gets, where one look at all of them
/// takes `look` seconds and `left` seconds are left.
fn part(look: f64, left: f64) -> f64 {
    let part = (left / (look * GOOD)).min(1.0);
    // Hardly larger isn't worth a new start.
    if part < FIRST * 1.8 { FIRST } else { part }
}

/// The size with this part of the pixels.
fn sized((width, height): (u32, u32), part: f64) -> (u32, u32) {
    let side = |length: u32| ((f64::from(length) * part.sqrt()) as u32).max(32);
    (side(width), side(height))
}

fn finish(state: &mut State, seed: u32) {
    state.finished.push_back(seed);
    while state.finished.len() > KEPT {
        state.finished.pop_front();
    }
}

fn hand_over(take: &Take, seed: u32, is_done: bool) -> Result<(), String> {
    let picture = take.picture(0.7).map_err(|error| error.0)?;
    let film = Film {
        seed,
        samples: picture.samples * (picture.width * picture.height / 64),
        width: picture.width,
        height: picture.height,
        pixels: picture.pixels,
    };
    let mut state = state();
    state.films.retain(|film| film.seed != seed);
    state.films.push_back(Arc::new(film));
    while state.films.len() > KEPT {
        state.films.pop_front();
    }
    if is_done {
        finish(&mut state, seed);
    }
    if let Some(waker) = &state.waker {
        waker.wake();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_scene_is_a_smaller_picture() {
        // 0.1 s for a look: all pixels. 1 s: as many as get enough looks. 5 s: the first one stays.
        assert_eq!(part(0.1, 12.0), 1.0);
        let some = part(1.0, 9.0);
        assert!(some > 0.6 && some < 0.7, "{some}");
        assert_eq!(part(5.0, 9.0), FIRST);
        assert_eq!(part(1.0, 0.0), FIRST);
        assert_eq!(sized((1600, 1000), FIRST), (800, 500));
        assert_eq!(sized((1600, 1000), 1.0), (1600, 1000));
    }

    #[test]
    fn a_card_gets_one_try() {
        let folder = std::env::temp_dir().join(format!("sanderling-film-{}", std::process::id()));
        let path = folder.join(MARK);
        let mark = Mark::set(&folder, "1").unwrap();
        assert!(mark.is_some() && path.exists());
        drop(mark);
        assert!(!path.exists());

        // The browser has ended without a word.
        std::mem::forget(Mark::set(&folder, "1").unwrap());
        assert!(Mark::set(&folder, "1").unwrap().is_none());
        assert!(path.exists());
        // The next version tries again.
        assert!(Mark::set(&folder, "2").unwrap().is_some());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
