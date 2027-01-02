//! What the start page makes of the day: a scene that nobody has seen before, out of how the user
//! says they are, what they talk about, the hour, the season and the moon.
//!
//! What was typed is gone once it is understood. What stays is how much of it was which feeling and
//! about what, in the memory of this process and until the day is over: neither the disk nor the
//! network ever sees it.

mod beach;
mod classify;
pub mod film;
mod garden;
pub mod land;
pub mod look;
mod make;
mod objects;
mod peaks;
mod sea;
mod things;
mod trees;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDateTime, TimeDelta, Timelike};

use self::classify::Meaning;
use self::look::{Description, Look};
use self::make::{Dice, Ground};
use crate::strip::{self, Colors};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mood {
    Happy,
    Excited,
    Calm,
    Love,
    Tired,
    Sad,
    Stressed,
    Angry,
    Focused,
    Bored,
    Unwell,
    Okay,
}

impl Mood {
    /// In the order of the numbers that the model gives.
    pub const ALL: [Self; 12] = [
        Self::Happy,
        Self::Excited,
        Self::Calm,
        Self::Love,
        Self::Tired,
        Self::Sad,
        Self::Stressed,
        Self::Angry,
        Self::Focused,
        Self::Bored,
        Self::Unwell,
        Self::Okay,
    ];
}

/// What stands close to the eyes, in front of the land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    Land,
    Garden,
    With(&'static objects::Object),
}

/// What there is to see on the start page.
#[derive(Debug)]
pub struct Scene {
    pub look: Look,
    /// What stands close to the eyes. Only the traced picture shows that.
    pub stage: Stage,
    /// A heading. Empty if nobody has said anything that can be seen, see `things`.
    pub says: Vec<String>,
    /// How many seconds the water takes to come and go.
    pub tide_takes: f32,
    /// Another number for each scene, which its land grows from.
    pub seed: u32,
    pub month: u32,
    /// How many seconds it has moved already when it is first seen. Such a scene goes on from another
    /// page, so it stays as it is and is not traced.
    pub starts: Option<f32>,
}

/// What somebody has said today.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Said {
    Something,
    /// They get help, and not a colour.
    Danger,
}

/// Without an answer, an empty tab gets a new scene if the last one is older than this.
const STAYS: Duration = Duration::from_secs(90);

struct Kept {
    scene: Rc<Scene>,
    /// What it was made for. A dark browser gets other ones.
    is_dark: bool,
    hour: u32,
    made: Instant,
}

/// The scene while nobody has said anything, after the welcome.
struct Home {
    scene: Rc<Scene>,
    is_night: bool,
    tint: Tint,
}

/// The colours that the browser gets from a scene, and whether they are for a dark one.
#[derive(Clone, Copy)]
struct Tint {
    colors: &'static [Colors; 2],
    is_night: bool,
    number: u32,
}

thread_local! {
    // All windows of a process are on one thread.
    static SAID: Cell<Option<(Meaning, i32)>> = const { Cell::new(None) };
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
    static TINT: Cell<Option<Tint>> = const { Cell::new(None) };
    static COUNT: Cell<u32> = const { Cell::new(0) };
    /// Made ahead, for the same answer.
    static NEXT: RefCell<Option<Kept>> = const { RefCell::new(None) };
    static HOME: RefCell<Option<Home>> = const { RefCell::new(None) };
    static LAST: Cell<Option<make::Place>> = const { Cell::new(None) };
}

fn meaning() -> Option<Meaning> {
    let (meaning, when) = SAID.get()?;
    if when != day() {
        forget();
        return None;
    }
    Some(meaning)
}

/// None if nobody has said anything today.
pub fn said() -> Option<Said> {
    Some(match meaning()? {
        Meaning::Feels { .. } => Said::Something,
        Meaning::Danger => Said::Danger,
    })
}

/// Whether whoever has written this may be in danger.
pub fn needs_help(text: &str) -> bool {
    classify::understand(text) == Some(Meaning::Danger)
}

/// Takes an answer. Returns whether there was anything in it.
pub fn answer(text: &str, is_dark: bool) -> bool {
    let Some(meaning) = classify::understand(text) else { return false };
    forget();
    SAID.set(Some((meaning, day())));
    another(is_dark);
    true
}

/// Takes an answer to where they like to be. Returns whether there was anything in it.
pub fn go_to(text: &str, is_dark: bool) -> bool {
    let Some(mut meaning) = classify::understand(text) else { return false };
    // It is about a place and not about how they are: nobody wishes for a storm over their desk.
    if let Meaning::Feels { feelings, .. } = &mut meaning {
        *feelings = [0.0; Mood::ALL.len()];
        feelings[Mood::Calm as usize] = 0.6;
        feelings[Mood::Happy as usize] = 0.4;
    }
    let hour = hour();
    let scene = Rc::new(make(Some(meaning), hour, is_dark, true));
    forget();
    SAID.set(Some((meaning, day())));
    NEXT.set(Some(Kept { scene, is_dark, hour, made: Instant::now() }));
    another(is_dark);
    true
}

/// The beach of the welcome is the scene from now on, until somebody says something. It is `time`
/// seconds old there.
pub fn stay(time: f32) {
    forget();
    HOME.set(Some(new_home(beach::is_night(hour()), time)));
}

fn new_home(is_night: bool, time: f32) -> Home {
    let (look, month) = (beach::look(is_night), Local::now().month());
    let scene = Scene { look, stage: Stage::Land, says: Vec::new(), tide_takes: f32::INFINITY, seed: 11 + u32::from(is_night), month, starts: Some(time) };
    // Nobody has asked for a dark browser.
    let tint = Tint { is_night: false, ..new_tint(&beach::colours(&scene.look)) };
    Home { scene: Rc::new(scene), is_night, tint }
}

/// None before the welcome. It follows the day.
fn home() -> Option<(Rc<Scene>, Tint)> {
    HOME.with_borrow_mut(|home| {
        let home = home.as_mut()?;
        let is_night = beach::is_night(hour());
        if home.is_night != is_night {
            *home = new_home(is_night, home.scene.starts.unwrap_or_default());
        }
        Some((home.scene.clone(), home.tint))
    })
}

pub fn forget() {
    SAID.set(None);
    KEPT.set(None);
    NEXT.set(None);
    TINT.set(None);
}

/// Makes another scene for the same answer.
pub fn another(is_dark: bool) {
    KEPT.set(NEXT.take().filter(|next| next.is_dark == is_dark && next.hour == hour()));
    let made = scene(is_dark);
    if said() != Some(Said::Something) {
        return;
    }
    TINT.set(Some(new_tint(&made.look)));
}

fn new_tint(look: &Look) -> Tint {
    COUNT.set(COUNT.get() + 1);
    // They stay until the browser closes, as everything that is drawn may hold on to them. That is
    // about 300 bytes for an answer.
    let colors = Box::leak(Box::new(strip::tinted(look)));
    Tint { colors, is_night: look.is_night(), number: COUNT.get() }
}

/// For a tab that has just opened.
pub fn freshen() {
    let is_old = |kept: &Kept| kept.made.elapsed() > STAYS;
    if SAID.get().is_none() && KEPT.with_borrow(|kept| kept.as_ref().is_some_and(is_old)) {
        KEPT.set(None);
    }
}

/// The scene of the moment.
pub fn scene(is_dark: bool) -> Rc<Scene> {
    let (meaning, hour) = (meaning(), hour());
    if let (None, Some((scene, _))) = (meaning, home()) {
        return scene;
    }
    let found = KEPT.with_borrow(|kept| {
        let kept = kept.as_ref()?;
        // One that somebody has asked for stays as it is.
        let fits = meaning.is_some() || kept.is_dark == is_dark && kept.hour == hour;
        fits.then(|| kept.scene.clone())
    });
    if let Some(scene) = found {
        return scene;
    }
    let scene = Rc::new(make(meaning, hour, is_dark, false));
    KEPT.set(Some(Kept { scene: scene.clone(), is_dark, hour, made: Instant::now() }));
    scene
}

/// The scene that follows if somebody asks for another one. None if nobody has said anything.
pub fn next(is_dark: bool) -> Option<Rc<Scene>> {
    let (meaning, hour) = (meaning()?, hour());
    if meaning == Meaning::Danger {
        return None;
    }
    if let Some(scene) = NEXT.with_borrow(|next| Some(next.as_ref()?.scene.clone())) {
        return Some(scene);
    }
    let scene = Rc::new(make(Some(meaning), hour, is_dark, false));
    NEXT.set(Some(Kept { scene: scene.clone(), is_dark, hour, made: Instant::now() }));
    Some(scene)
}

fn make(meaning: Option<Meaning>, hour: u32, is_dark: bool, is_fair: bool) -> Scene {
    let now = Local::now().naive_local();
    let days = now.num_days_from_ce() - 730_120;
    let mut ground = Ground { hour, month: now.month(), moon: make::moon(f64::from(days) + 0.9), is_dark, is_fair, last: LAST.get(), ..Ground::default() };
    match meaning {
        Some(Meaning::Danger) => {
            // Early light.
            return Scene { look: make::dawn(), stage: Stage::Land, says: Vec::new(), tide_takes: 11.0, seed: 7, month: now.month(), starts: None };
        }
        Some(Meaning::Feels { feelings, topics, thing, when }) => {
            (ground.feelings, ground.topics, ground.thing, ground.when) = (feelings, topics, thing, when);
        },
        None => {}
    }
    let mut seed = [0; 8];
    if getrandom::fill(&mut seed).is_err() {
        seed = u64::from(now.nanosecond()).to_le_bytes();
    }
    let made = make::make(&ground, &mut Dice::new(u64::from_le_bytes(seed)));
    LAST.set(Some(made.place));
    let Description { look, says } = made.description;
    let says = if meaning.is_some() { says } else { Vec::new() };
    Scene { look, stage: made.stage, says, tide_takes: made.tide_takes, seed: u32::from_le_bytes([seed[0], seed[1], seed[2], seed[3]]), month: now.month(), starts: None }
}

/// What the browser's own colours are now, light and dark. None without an answer.
pub fn colours() -> Option<&'static [Colors; 2]> {
    Some(tint()?.colors)
}

/// Whether the browser turns dark. Nothing ever turns a dark one light, which would blind people at
/// night.
pub fn is_night() -> bool {
    tint().is_some_and(|tint| tint.is_night)
}

/// Another number with each change of the colours, and 0 without any.
pub fn number() -> u32 {
    tint().map_or(0, |tint| tint.number)
}

fn tint() -> Option<Tint> {
    match said() {
        Some(_) => TINT.get(),
        None => Some(home()?.1),
    }
}

pub fn hour() -> u32 {
    Local::now().hour()
}

/// The number of the day, which begins at four in the morning: before that, people are still up.
pub fn day() -> i32 {
    day_of(Local::now().naive_local())
}

fn day_of(time: NaiveDateTime) -> i32 {
    (time - TimeDelta::hours(4)).num_days_from_ce()
}

/// Whether the start page asks, as the settings say.
pub fn turn(is_on: bool) {
    if !is_on && SAID.get().is_some() {
        forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_begin_when_people_get_up() {
        let time = |text| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        let evening = day_of(time("2027-01-01 22:00"));
        assert_eq!(day_of(time("2027-01-02 03:59")), evening);
        assert_eq!(day_of(time("2027-01-02 04:00")), evening + 1);
    }

    #[test]
    fn what_was_said_counts_until_it_is_taken_back() {
        assert!(!answer("  ", false));
        assert!(answer("calm and happy", false));
        let (first, number_before) = (scene(false), number());
        assert_eq!((said(), first.says.len()), (Some(Said::Something), 0));
        assert!(Rc::ptr_eq(&first, &scene(true)), "it stays as it is");
        another(false);
        assert!(scene(false).look != first.look && number() != number_before);
        assert!(answer("i want to end my life", false));
        assert!(said() == Some(Said::Danger) && colours().is_none() && scene(false).says.is_empty());
        turn(false);
        turn(true);
        assert_eq!((said(), number()), (None, 0));
    }

    #[test]
    fn the_beach_stays_until_somebody_says_something() {
        stay(40.0);
        let (beach, colors) = (scene(false), number());
        assert!(said().is_none() && colors != 0 && colours().is_some() && !is_night());
        assert!(Rc::ptr_eq(&beach, &scene(true)) && next(false).is_none() && beach.starts == Some(40.0));
        freshen();
        assert!(Rc::ptr_eq(&beach, &scene(false)) && number() == colors);

        assert!(!go_to(" ", false) && Rc::ptr_eq(&beach, &scene(false)));
        for _ in 0..50 {
            assert!(go_to("in my garden, when I am sad", false));
            let garden = scene(false);
            assert!(said() == Some(Said::Something) && garden.stage == Stage::Garden && garden.look.0[look::RAIN] == 0.0);
            assert!(garden.starts.is_none() && number() != colors);
        }
        assert!(go_to("i want to end my life", false));
        assert!(said() == Some(Said::Danger) && colours().is_none(), "help, and not a colour");
        HOME.set(None);
        forget();
    }

    #[test]
    fn days_are_counted_from_2000() {
        let first = chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        assert_eq!(first.num_days_from_ce(), 730_120);
    }
}
