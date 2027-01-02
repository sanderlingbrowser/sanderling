//! What an empty tab shows: a place that lives, a question, and the sites that are used most.
//!
//! The question is how the user is doing. What they answer becomes a scene that nobody has seen
//! before, and the colours of the browser, see `mood`. Nobody has to answer: typing goes to the
//! address bar as ever, and after "Not now" it is quiet until the next day.
//!
//! A word opens the to-do list, which then takes the place of the other words. It begins with the main
//! focus of the day.
//!
//! The scene moves while somebody is there, and then comes to rest, so that an open empty tab costs
//! no work.

mod bird;
mod confetti;
pub mod film;
mod layout;
mod scene;
mod shade;

use std::f32::consts::TAU;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{BezPath, Point, Rect, Shape as _, Vec2};
use winit::window::Theme;

pub use self::bird::draw_bird;
use self::confetti::{Burst, Cannon};
use self::layout::{Layout, PILL_HEIGHT};
use self::scene::{Lay, Scene};
use crate::canvas::{Canvas, Color};
use crate::mood::look::{DEEP, Look as View, SHALLOW};
use crate::mood::{self, Said};
use crate::overlay::Room;
use crate::parts::{Kind, Part};
use crate::strip::{self, Colors, rounded, scaled};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;
use crate::todo::{self, Task};

pub const MOST_SITES: usize = 8;
/// The icon of a site.
pub const ICON: f64 = 32.0;
const NOTE: &str = "Early preview: not for banking, passwords or anything private yet.";
/// The line below the heading, for somebody who may be in danger.
const LINE: f64 = 18.0;
/// The letters of the heading are this much closer together, as a part of its size.
const CLOSER: f32 = -0.022;
const WORD_SIZE: f64 = 16.0;
const SITE_SIZE: f64 = 14.0;
const NOTE_SIZE: f64 = 12.5;
/// How much larger the text in the text box is than that of the address bar.
const FIELD_SCALE: f64 = 1.42;
/// The same for the one of the to-do list, which is as large as the words.
const ENTRY_SCALE: f64 = WORD_SIZE / strip::TEXT_SIZE;
/// Where the text of the to-do list begins, next to the circles.
const ENTRY: f64 = 30.0;
const ASK: &str = "How are you feeling?";
const ASK_PLACE: &str = "Where do you prefer to work?";
/// Next to the orb in the first tab, so that people know what it does.
const CHANGE: &str = "Change the view";
/// How wide the orb is.
const ORB: f64 = 24.0;
/// Where the water is at first, as an angle.
const TIDE: f32 = 2.2;
const HINT: &str = "In your own words. It stays on this computer.";
/// What matters of it, for a narrow window.
const SHORT_HINT: &str = "It stays on this computer.";
/// For somebody who may be in danger.
const HELP: [&str; 3] = [
    "You don't have to carry this alone.",
    "Talking to someone can help, right now, and it's free and confidential.",
    "In the US, call or text 988. If you're in immediate danger, call your local emergency number.",
];

/// Paper, ink and one warm colour, as on the page for somebody new. Everything else is the scene's.
const PAPER: Color = Color::from_rgb8(0xff, 0xfd, 0xf8);
const INK: Color = Color::from_rgb8(0x0c, 0x2a, 0x30);
const FAINT: Color = Color::from_rgb8(0x5b, 0x6d, 0x70);
const CORAL: Color = Color::from_rgb8(0xb8, 0x4a, 0x22);
const DARK_CORAL: Color = Color::from_rgb8(0x9c, 0x3c, 0x1a);

/// How far above the words the shade begins, as a part of the page.
const SHADE_ABOVE: f64 = 0.22;

/// The numbers of the parts that are always the same. Those of the sites start at 0.
pub const ANSWER: usize = 1000;
const FIRST_BUTTON: usize = 1001;
/// Each line of the to-do list has two: itself, and what takes it away.
const FIRST_ROW: usize = 2000;

const LIST: &str = "To-do";
const ADD: &str = "Add a to-do";
const ASK_FOCUS: &str = "What is your main focus today?";
const FOCUS: &str = "Your main focus today";
const ALL_DONE: &str = "All done for today.";
/// The size of the text of the main focus.
const FOCUS_SIZE: f64 = 25.0;
/// How far the mouse has to go with a line of the list to move it.
const DRAGS: f64 = 4.0;

/// How long one mood takes to become another.
const MELTS: f32 = 2.6;
/// How long the shore moves after somebody was there, and how long it takes to come to rest.
const AWAKE: f32 = 45.0;
const RESTS: f32 = 3.0;
/// Between two pictures, for a page that moves.
const STEP: Duration = Duration::from_millis(16);

/// Something to click on.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// The address of a page.
    Site(String),
    /// The text box for how they are.
    Answer,
    /// Takes what is in it.
    Say,
    NotNow,
    /// Makes another scene.
    Another,
    /// Asks again.
    Again,
    /// The orb: asks where they would like to be.
    Place,
    /// A page with people to talk to.
    Help,
    /// Shows the to-do list, or the other words again.
    List,
    /// A line of the to-do list, which is done, or not after all.
    Task(u64),
    /// Takes that line away.
    Remove(u64),
}

impl Item {
    fn name(&self) -> &'static str {
        match self {
            Self::Say => "Show me",
            Self::NotNow => "Not now",
            Self::Another => "Another scene",
            Self::Again => "Ask me again",
            Self::Help => "Find someone to talk to",
            _ => "",
        }
    }
}

/// What the page says above the sites.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Talk {
    Asks,
    /// They have said something.
    Scene,
    Danger,
    /// They do not want to be asked now.
    Quiet,
    /// The first tab after the welcome.
    Arrived,
    /// Asks where they would like to be.
    Place,
}

/// Whom it greets, and with what.
#[derive(Clone, Debug, Default, PartialEq)]
struct Greeting {
    /// Follows the clock.
    hello: &'static str,
    name: Option<String>,
    /// What came of the welcome, in the first tab after it. Empty if that is nothing.
    arrival: Option<String>,
}

fn hello(hour: u32) -> &'static str {
    match hour {
        4..12 => "Good morning",
        12..18 => "Good afternoon",
        _ => "Good evening",
    }
}

impl Greeting {
    fn words(&self) -> String {
        match &self.name {
            Some(name) => format!("{}, {name}.", self.hello),
            None => format!("{}.", self.hello),
        }
    }
}

impl Talk {
    /// The first is the heading.
    fn words(self, scene: &mood::Scene, greeting: &Greeting) -> Vec<String> {
        let says = match self {
            // Nothing cheerful next to it, and no name.
            Self::Danger => return HELP.map(str::to_owned).to_vec(),
            Self::Asks => return vec![format!("{} {ASK}", greeting.words())],
            Self::Place => return vec![ASK_PLACE.to_owned()],
            Self::Scene => scene.says.clone(),
            Self::Arrived | Self::Quiet => Vec::new(),
        };
        match greeting {
            Greeting { arrival: Some(line), .. } if line.is_empty() => vec![greeting.words()],
            Greeting { arrival: Some(line), .. } => vec![greeting.words(), line.clone()],
            Greeting { name: Some(_), .. } => [vec![greeting.words()], says].concat(),
            _ => says,
        }
    }

    fn buttons(self) -> &'static [Item] {
        match self {
            Self::Asks => &[Item::Say, Item::NotNow, Item::Place],
            Self::Place => &[Item::Say, Item::NotNow],
            Self::Scene => &[Item::Place, Item::Another, Item::Again],
            Self::Danger => &[Item::Help, Item::Again],
            Self::Arrived | Self::Quiet => &[Item::Place],
        }
    }
}

pub struct Site {
    url: String,
    name: String,
    host: String,
    icon: Option<Arc<Pixmap>>,
    /// Whether nobody could see it on a light ground.
    is_light: bool,
}

/// What people call a site: the part of its title that is like its address, or a short title.
fn short_name(url: &str, title: &str, host: &str) -> String {
    let host = host.strip_prefix("www.").unwrap_or(host);
    let plain = |text: &str| text.chars().filter(|letter| letter.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let labels: Vec<String> = host.split('.').map(plain).collect();
    let mut pieces = title.split([':', '|', '·', '•', '–', '—']).flat_map(|piece| piece.split(" - ")).map(str::trim);
    let is_name = |piece: &&str| {
        let piece = plain(piece);
        !piece.is_empty() && labels.iter().rev().skip(1).any(|label| *label == piece)
    };
    if let Some(name) = pieces.find(is_name) {
        return name.to_owned();
    }
    let is_front = url::Url::parse(url).is_ok_and(|url| url.path() == "/");
    let title = title.trim();
    // The start of a site is better known by its address than by its slogan.
    match title.chars().count() {
        0 => host.to_owned(),
        count if is_front && count > 20 => host.to_owned(),
        _ => title.to_owned(),
    }
}

/// Whether nearly all that there is of a picture is white.
fn is_light(icon: &Pixmap) -> bool {
    let there = icon.data().iter().filter(|pixel| pixel.a > 128);
    let (mut all, mut light) = (0, 0);
    for pixel in there {
        all += 1;
        light += usize::from(pixel.r.min(pixel.g).min(pixel.b) > 200);
    }
    // A white ground with something on it can be seen.
    all > 0 && light * 100 >= all * 97
}

impl Site {
    pub fn new(url: String, title: &str, host: String) -> Self {
        let name = short_name(&url, title, &host);
        Self {
            name,
            url,
            host,
            icon: None,
            is_light: false,
        }
    }
}

/// What it was drawn for.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    /// Whether the picture shows what the heading speaks of.
    has_heading: bool,
    width: f64,
    height: f64,
    scale: f64,
    /// Whether there is a scene behind it.
    has_scene: bool,
}

/// A line of the to-do list that the mouse has hold of. Places are as in the layout.
struct Drag {
    id: u64,
    from: Point,
    at: Point,
    /// Whether it goes along with the mouse. Before that it is a click.
    is_moving: bool,
}

/// What came of pressing on a line of the to-do list.
pub enum Dropped {
    Click(u64),
    /// Before so many of the others that are left, or to be the main focus.
    Moved(u64, Option<usize>),
}

/// A scene, how good the traced picture of it is, and where the words begin in a thousand parts.
type Shaded = (u32, u32, u32);

/// What draws the shore. It outlives the page, as a graphics card takes a while to get ready for it.
pub struct Shore {
    scene: Scene,
    /// What was drawn ahead: the size of the page and the scene.
    ready: Option<(f64, f64, View)>,
}

impl Shore {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self { scene: Scene::new(window), ready: None }
    }

    /// Draws it once, without showing it.
    pub fn get_ready(&mut self, size: (f64, f64), scene: &mood::Scene) {
        self.scene.work_out(size, &scene.look, scene.starts.unwrap_or_default(), TIDE);
        self.ready = Some((size.0, size.1, scene.look));
    }
}

/// The time of the shore, which is not that of the clock: it goes slower in some moods, and stands
/// still while nobody is there.
struct Life {
    scene: Rc<mood::Scene>,
    /// When this scene took the place of another. None is long ago.
    changed: Option<Instant>,
    /// When somebody was there last.
    used: Instant,
    drawn: Option<Instant>,
    seconds: f32,
    tide: f32,
}

impl Life {
    fn new(scene: Rc<mood::Scene>) -> Self {
        // Not the same picture each time, unless it goes on from another page.
        let seconds = scene.starts.unwrap_or((mood::hour() * 97) as f32);
        Self {
            scene,
            changed: None,
            used: Instant::now(),
            drawn: None,
            seconds,
            tide: TIDE,
        }
    }

    fn change(&mut self, scene: Rc<mood::Scene>) {
        self.scene = scene;
        self.changed = Some(Instant::now());
        self.used = Instant::now();
    }

    /// How much of the scene has come out of the one before.
    fn arrived(&self, now: Instant) -> f32 {
        let Some(changed) = self.changed else { return 1.0 };
        let part = (now.duration_since(changed).as_secs_f32() / MELTS).min(1.0);
        part * part * (3.0 - 2.0 * part)
    }

    /// How fast everything goes: 1, and less on the way to a rest.
    fn pace(&self, now: Instant) -> f32 {
        let alone = now.duration_since(self.used).as_secs_f32() - AWAKE;
        (1.0 - alone / RESTS).clamp(0.0, 1.0)
    }

    fn go_on(&mut self, now: Instant) {
        // After a pause it goes on from where it was.
        let passed = self.drawn.map_or(0.0, |drawn| now.duration_since(drawn).as_secs_f32().min(0.1));
        let passed = passed * self.pace(now);
        self.seconds += passed;
        self.tide = (self.tide + passed * TAU / self.scene.tide_takes) % (TAU * 6.0);
        self.drawn = Some(now);
    }
}

pub struct StartPage {
    canvas: Canvas,
    sites: Vec<Site>,
    /// Of the history that the sites are from.
    pub revision: Option<u64>,
    hovered: Option<usize>,
    drawn: Option<Look>,
    /// Where the part with the text is on the window, in pixels of the screen, and the scale.
    corner: Point,
    /// Where the page begins, in the same measure.
    top: f64,
    layout: Layout,
    scale: f64,
    talk: Talk,
    /// Whether the to-do list is there instead of what it says.
    is_listing: bool,
    /// Whether it asks for a place instead.
    asks_place: bool,
    /// The lines of it that there is room for, and the number of the list that they are from.
    tasks: Vec<Task>,
    /// Whether the first of them is the main focus of the day.
    has_focus: bool,
    /// How many more there are.
    hidden: usize,
    list: u32,
    drag: Option<Drag>,
    /// Everything for the day is done.
    burst: Option<Burst>,
    cannon: Option<Cannon>,
    window: Rc<WindowRenderingContext>,
    greeting: Greeting,
    /// The words that are there now.
    said: Vec<String>,
    pub field: TextField,
    /// Whether typing goes to it.
    is_typing: bool,
    life: Life,
    /// The size of the shore that was worked out last, if nothing has changed in it since.
    resting: Option<(f64, f64, View)>,
    /// Whether the scene is another one than in the last picture.
    is_changed: bool,
    headings: Fonts,
    /// How strong the shade behind the words is for the scene, and for the traced picture of it, each
    /// with what it was worked out for.
    shades: [Option<(Shaded, f32)>; 2],
    /// Whether the window is in front.
    pub is_watched: bool,
}

impl StartPage {
    /// `asks` is whether the question may be there.
    pub fn new(window: Rc<WindowRenderingContext>, theme: Theme, asks: bool) -> Self {
        mood::freshen();
        let talk = talk_now(asks);
        Self {
            canvas: Canvas::new(window.clone()),
            sites: Vec::new(),
            revision: None,
            hovered: None,
            drawn: None,
            corner: Point::ZERO,
            top: 0.0,
            layout: Layout::default(),
            scale: 1.0,
            talk,
            is_listing: false,
            asks_place: false,
            tasks: Vec::new(),
            has_focus: false,
            hidden: 0,
            list: 0,
            drag: None,
            burst: None,
            cannon: None,
            window,
            greeting: Greeting::default(),
            said: Vec::new(),
            field: TextField::default(),
            is_typing: false,
            life: Life::new(mood::scene(theme == Theme::Dark)),
            resting: None,
            is_changed: false,
            headings: Fonts::heading(),
            shades: [None; 2],
            is_watched: true,
        }
    }

    /// Takes over what was said, perhaps in another window. Returns whether that changes anything.
    pub fn follow(&mut self, theme: Theme, asks: bool, name: Option<&str>, arrival: Option<&str>) -> bool {
        let talk = talk_now(asks);
        let is_new = talk != self.talk;
        if is_new {
            self.talk = talk;
            // Nobody in danger should find chores there.
            self.is_listing &= talk != Talk::Danger;
            self.asks_place = false;
            self.field.set("");
            self.hovered = None;
            self.drawn = None;
        }
        let greeting = Greeting {
            hello: hello(mood::hour()),
            name: name.map(str::to_owned),
            arrival: arrival.map(str::to_owned),
        };
        let is_greeted = greeting == self.greeting;
        if !is_greeted {
            self.greeting = greeting;
            self.hovered = None;
            self.drawn = None;
        }
        let scene = mood::scene(theme == Theme::Dark);
        let is_other = !Rc::ptr_eq(&scene, &self.life.scene);
        if is_other {
            self.life.change(scene);
            self.is_changed = true;
            self.drawn = None;
        }
        let is_listed = self.list == todo::number();
        if !is_listed {
            self.list = todo::number();
            self.hovered = None;
            self.drawn = None;
        }
        is_new || is_other || !is_greeted || !is_listed
    }

    /// What it says now.
    fn talk(&self) -> Talk {
        match self.talk {
            Talk::Danger => Talk::Danger,
            _ if self.asks_place => Talk::Place,
            Talk::Asks | Talk::Quiet if self.greeting.arrival.is_some() => Talk::Arrived,
            talk => talk,
        }
    }

    /// Whether it asks for a place.
    pub fn asks_place(&self) -> bool {
        self.asks_place
    }

    pub fn ask_place(&mut self, asks: bool) {
        self.show_list(false);
        self.asks_place = asks;
    }

    pub fn is_listing(&self) -> bool {
        self.is_listing
    }

    /// Shows the to-do list, or the other words again. What was typed for one is not for the other.
    pub fn show_list(&mut self, is_listing: bool) {
        self.is_listing = is_listing;
        self.asks_place = false;
        self.drag = None;
        self.field = TextField::default();
        self.hovered = None;
        self.drawn = None;
    }

    /// Takes hold of a line of the to-do list. It is moved, or clicked on, when the mouse lets go.
    pub fn hold(&mut self, id: u64, cursor: DevicePoint) {
        let from = self.in_layout(cursor);
        self.drag = Some(Drag { id, from, at: from, is_moving: false });
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.is_moving)
    }

    /// Forgets what the mouse had hold of.
    pub fn let_go(&mut self) {
        if self.drag.take().is_some() {
            self.drawn = None;
        }
    }

    /// The mouse lets go.
    pub fn release(&mut self) -> Option<Dropped> {
        let to = self.target();
        let drag = self.drag.take()?;
        self.drawn = None;
        Some(match to {
            Some((before, _)) => Dropped::Moved(drag.id, before),
            None => Dropped::Click(drag.id),
        })
    }

    /// Where the line that the mouse moves would go, see `todo::place`, and how far down that is.
    fn target(&self) -> Option<(Option<usize>, f64)> {
        let drag = self.drag.as_ref().filter(|drag| drag.is_moving)?;
        let (own, entry) = (self.tasks.iter().position(|task| task.id == drag.id)?, self.layout.field?);
        let middle = self.layout.rows.get(own)?.0.center().y + drag.at.y - drag.from.y;
        if middle < entry.y0 + entry.height() / 2.0 {
            let top = self.layout.rows.first().filter(|_| self.has_focus).map_or(entry.y0, |(row, _)| row.y0);
            return Some((None, top));
        }
        let others = self.tasks.iter().zip(&self.layout.rows).skip(usize::from(self.has_focus));
        let others: Vec<Rect> = others.filter(|(task, _)| task.done.is_none() && task.id != drag.id).map(|(_, (row, _))| *row).collect();
        let before = others.iter().filter(|row| row.center().y < middle).count();
        let place = match (others.get(before), others.last()) {
            (Some(next), _) => next.y0,
            (None, Some(last)) => last.y1,
            (None, None) => entry.y1 + 6.0,
        };
        Some((Some(before), place))
    }

    /// The line of the to-do list that this part is.
    pub fn part_task(&self, part: usize) -> Option<u64> {
        let row = part.checked_sub(FIRST_ROW).filter(|row| row % 2 == 0)?;
        self.tasks.get(row / 2).map(|task| task.id)
    }

    /// Where the line with this part goes with one step up or down: which one is placed, and where.
    pub fn step(&self, part: usize, is_up: bool) -> Option<(u64, Option<usize>)> {
        let index = part.checked_sub(FIRST_ROW).filter(|row| row % 2 == 0)? / 2;
        let task = self.tasks.get(index).filter(|task| task.done.is_none())?;
        let others = self.tasks.iter().skip(usize::from(self.has_focus)).filter(|task| task.done.is_none());
        match index.checked_sub(usize::from(self.has_focus)) {
            Some(0) if is_up => Some((task.id, None)),
            Some(at) if is_up => Some((task.id, Some(at - 1))),
            Some(at) => (at + 1 < others.count()).then_some((task.id, Some(at + 1))),
            None if is_up => None,
            // The next one takes its place.
            None => Some((others.map(|task| task.id).next()?, None)),
        }
    }

    /// The part of a line of the to-do list.
    pub fn part_of(id: u64) -> Option<usize> {
        let (focus, others) = todo::tasks();
        Some(FIRST_ROW + 2 * focus.iter().chain(&others).position(|task| task.id == id)?)
    }

    /// Everything for today is done, and this was the last of it.
    pub fn celebrate(&mut self, id: u64) {
        if servo::REDUCES_MOTION.load(Ordering::Relaxed) {
            return;
        }
        let Some(index) = self.tasks.iter().position(|task| task.id == id) else { return };
        let Some((row, _)) = self.layout.rows.get(index) else { return };
        let from = (self.corner.to_vec2() + Vec2::new(row.x0 + 10.0, row.center().y) * self.scale).to_point();
        let reach = ((from.y - self.top) / self.scale) as f32;
        self.burst = Some(Burst::new([from.x as f32, from.y as f32], reach, id ^ u64::from(todo::number()) << 32));
    }

    /// Draws the burst over everything, and forgets it once it is over.
    fn draw_burst(&mut self, shore: &Shore, now: Instant, place: [f32; 4]) {
        let size = [place[2], place[3]];
        if self.burst.as_ref().is_none_or(|burst| burst.is_over(now)) {
            (self.burst, self.cannon) = (None, None);
            return;
        }
        if self.cannon.as_ref().is_none_or(|cannon| !cannon.fits(size)) {
            self.cannon = Cannon::new(self.window.clone(), size, shore.scene.is_lively());
        }
        let (Some(burst), Some(cannon)) = (&self.burst, &self.cannon) else {
            self.burst = None;
            return;
        };
        self.life.drawn = Some(now);
        let texture = cannon.draw(burst, now, place, self.scale as f32);
        shore.scene.lay(&[Lay { texture, place, part: [0.0, 0.0, 1.0, 1.0], tint: [1.0; 4] }]);
    }

    fn in_layout(&self, cursor: DevicePoint) -> Point {
        Point::new(
            (f64::from(cursor.x) - self.corner.x) / self.scale,
            (f64::from(cursor.y) - self.corner.y) / self.scale,
        )
    }

    /// Those that are there now.
    fn buttons(&self) -> Vec<Item> {
        match self.talk() {
            _ if self.is_listing => vec![Item::List],
            Talk::Danger => Talk::Danger.buttons().to_vec(),
            talk => [talk.buttons(), &[Item::List]].concat(),
        }
    }

    fn button_name(&self, item: &Item) -> String {
        match (item, todo::left()) {
            (Item::List, _) if self.is_listing => "Close".to_owned(),
            (Item::List, 0) => LIST.to_owned(),
            (Item::List, left) => format!("{LIST} ({left})"),
            (Item::Place, _) if self.talk() == Talk::Arrived => CHANGE.to_owned(),
            _ => item.name().to_owned(),
        }
    }

    /// Call this after changing the text box or whether it has the keys.
    pub fn typed(&mut self, is_typing: bool) {
        self.is_typing = is_typing;
        self.drawn = None;
        self.life.used = Instant::now();
    }

    pub fn is_typing(&self) -> bool {
        self.is_typing
    }

    /// Somebody is there, so the shore moves.
    pub fn used(&mut self) {
        self.life.used = Instant::now();
    }

    /// When it has to be drawn again. None if it stands still.
    pub fn next_picture(&self, shore: Option<&Shore>) -> Option<Instant> {
        if self.burst.is_some() {
            return Some(self.life.drawn.unwrap_or_else(Instant::now) + STEP);
        }
        self.next_scene(shore)
    }

    /// The same for the scene alone.
    fn next_scene(&self, shore: Option<&Shore>) -> Option<Instant> {
        // A traced picture comes in softly, and then stands still.
        if let Some(shore) = shore
            && let Some(part) = shore.scene.film_arrived(self.life.scene.seed, Instant::now())
        {
            return (part < 1.0).then(|| self.life.drawn.unwrap_or_else(Instant::now) + STEP);
        }
        let is_lively = shore.is_some_and(|shore| shore.scene.is_lively())
            && self.is_watched
            && !servo::REDUCES_MOTION.load(Ordering::Relaxed);
        let drawn = self.life.drawn?;
        (is_lively && self.life.pace(drawn) > 0.0).then(|| drawn + STEP)
    }

    /// Whether a better picture of the scene has been made than the one that is there.
    pub fn has_film(&self, shore: Option<&Shore>) -> bool {
        shore.is_some_and(|shore| film::newer(self.life.scene.seed, shore.scene.film()).is_some())
    }

    fn has_field(&self) -> bool {
        matches!(self.talk(), Talk::Asks | Talk::Place) && !self.is_listing
    }

    /// Shows these sites. Returns the hosts whose icons are missing.
    pub fn show(&mut self, mut sites: Vec<Site>) -> Vec<String> {
        for site in &mut sites {
            let known = self.sites.iter().find(|known| known.host == site.host);
            if let Some(known) = known {
                (site.icon, site.is_light) = (known.icon.clone(), known.is_light);
            }
        }
        self.sites = sites;
        self.hovered = None;
        self.drawn = None;
        let unknown = self.sites.iter().filter(|site| site.icon.is_none());
        unknown.map(|site| site.host.clone()).collect()
    }

    pub fn wants_icon(&self, host: &str) -> bool {
        self.sites.iter().any(|site| site.host == host)
    }

    pub fn set_icon(&mut self, host: &str, icon: Pixmap) {
        if let Some(site) = self.sites.iter_mut().find(|site| site.host == host) {
            site.is_light = is_light(&icon);
            site.icon = Some(Arc::new(icon));
            self.drawn = None;
        }
    }

    /// None if the mouse is on something else. Returns whether that changes how it looks.
    pub fn mouse_moved(&mut self, cursor: Option<DevicePoint>) -> bool {
        let point = cursor.map(|cursor| self.in_layout(cursor));
        if let (Some(point), Some(drag)) = (point, &mut self.drag) {
            let can_move = self.tasks.iter().any(|task| task.id == drag.id && task.done.is_none());
            drag.is_moving |= can_move && (point - drag.from).hypot() > DRAGS;
            drag.at = point;
            if drag.is_moving {
                self.drawn = None;
                return true;
            }
        }
        let hovered = point.and_then(|point| {
            let found = self.layout.sites.iter().position(|place| place.contains(point));
            let field = || self.layout.field.is_some_and(|field| field.contains(point)).then_some(ANSWER);
            let button = || {
                let index = self.layout.buttons.iter().position(|place| place.contains(point))?;
                Some(FIRST_BUTTON + index)
            };
            let row = || {
                let rows = self.layout.rows.iter().flat_map(|(row, remove)| [row, remove]);
                Some(FIRST_ROW + rows.into_iter().position(|place| place.contains(point))?)
            };
            // One of the buttons is in the text box.
            found.or_else(button).or_else(row).or_else(field)
        });
        let is_changed = hovered != self.hovered;
        if is_changed {
            self.hovered = hovered;
            self.drawn = None;
        }
        is_changed
    }

    /// The sites come first, by their numbers. The line at the end has one that
    /// no other part gets.
    pub fn parts(&self) -> Vec<Part> {
        let part = |id, kind, name: &str, place| {
            Part::new(id, kind, name, place, self.corner, self.scale)
        };
        let mut parts = Vec::new();
        let layout = &self.layout;
        for (index, (words, baseline)) in self.said.iter().zip(&layout.lines).enumerate() {
            let place = Rect::new(layout.margin, baseline - 24.0, layout.margin + 400.0, baseline + 8.0);
            parts.push(part(usize::MAX - 1 - index, Kind::Text, words, place));
        }
        let field = layout.field.map(|place| {
            let name = match self.talk() {
                _ if self.is_listing => self.entry_hint(),
                Talk::Place => ASK_PLACE,
                _ => ASK,
            };
            Part::field(ANSWER, name, &self.field, place, self.corner, self.scale)
        });
        let focus = usize::from(self.has_focus);
        for (index, (task, (row, remove))) in self.tasks.iter().zip(&layout.rows).enumerate() {
            if index == focus {
                parts.extend(field.clone());
            }
            parts.push(part(FIRST_ROW + 2 * index, Kind::Check(task.done.is_some()), &task.text, *row));
            let name = format!("Remove {}", task.text);
            parts.push(part(FIRST_ROW + 2 * index + 1, Kind::Button, &name, *remove));
        }
        if self.tasks.len() <= focus {
            parts.extend(field);
        }
        for (index, (item, place)) in self.buttons().iter().zip(&layout.buttons).enumerate() {
            let name = if *item == Item::Place { ASK_PLACE.to_owned() } else { self.button_name(item) };
            parts.push(part(FIRST_BUTTON + index, Kind::Button, &name, *place));
        }
        for (index, (site, place)) in self.sites.iter().zip(&self.layout.sites).enumerate() {
            parts.push(part(index, Kind::Button, &site.name, *place).with_value(&site.host));
        }
        if let (1.., Some(place)) = (self.hidden, layout.buttons.last().filter(|_| self.is_listing)) {
            let place = Rect::new(place.x1 + 26.0, place.y0, place.x1 + 126.0, place.y1);
            parts.push(part(usize::MAX - 100, Kind::Text, &more(self.hidden), place));
        }
        let note = Rect::new(layout.margin, layout.note - 14.0, layout.margin + 400.0, layout.note + 4.0);
        parts.push(part(usize::MAX, Kind::Text, NOTE, note));
        parts
    }

    /// What the mouse is on.
    pub fn hovered(&self) -> Option<Item> {
        let index = self.hovered?;
        if index == ANSWER {
            return Some(Item::Answer);
        }
        if let Some(row) = index.checked_sub(FIRST_ROW) {
            let id = self.tasks.get(row / 2)?.id;
            return Some(if row % 2 == 0 { Item::Task(id) } else { Item::Remove(id) });
        }
        if let Some(button) = index.checked_sub(FIRST_BUTTON) {
            return self.buttons().get(button).cloned();
        }
        self.sites.get(index).map(|site| Item::Site(site.url.clone()))
    }

    /// Whether the mouse is on the text box.
    pub fn is_on_text(&self) -> bool {
        self.hovered == Some(ANSWER)
    }

    /// How much larger the text in the text box is than that of the address bar.
    fn field_scale(&self) -> f64 {
        if self.is_listing { ENTRY_SCALE } else { FIELD_SCALE }
    }

    /// The part of the text box with the text, in the measures of `strip::draw_field`, which are
    /// smaller.
    fn text_area(&self, field: Rect) -> Rect {
        let area = if self.is_listing {
            Rect::new(field.x0 + ENTRY - 8.0 * ENTRY_SCALE, field.y0, field.x1, field.y1)
        } else {
            let right = self.layout.buttons.first().map_or(field.x1, |button| button.x0) - 4.0;
            Rect::new(field.x0 + 10.0, field.y0 + 8.0, right, field.y1 - 8.0)
        };
        area.scale_from_origin(1.0 / self.field_scale())
    }

    /// Puts the cursor in the text box where the mouse is.
    pub fn press_field(&mut self, cursor: DevicePoint, select: bool, fonts: &mut Fonts) {
        let Some(place) = self.layout.field else { return };
        let x = (f64::from(cursor.x) - self.corner.x) / self.scale / self.field_scale();
        let scale = self.scale * self.field_scale();
        let place = self.text_area(place);
        let position = strip::field_position(fonts, &self.field, place, self.is_typing, scale, x);
        self.field.move_to(position, select && self.is_typing);
    }

    /// Draws it once without a scene. Returns whether it did, which is not the case after the first time.
    pub fn draw_words(&mut self, fonts: &mut Fonts, room: Room) -> bool {
        if self.drawn.is_some() {
            return false;
        }
        let (width, height) = (room.width - room.left, room.height - room.top);
        // What the heading speaks of is not there yet.
        let look = Look { has_heading: false, width, height, scale: room.scale, has_scene: false };
        self.drawn = Some(look);
        self.scale = room.scale;
        self.draw_content(fonts, look);
        let all = (room.left.round() as i32, room.top.round() as i32, width.ceil() as i32, height.ceil() as i32);
        self.canvas.fill_window(all, INK);
        let content = (self.layout.height * room.scale).round();
        self.corner = Point::new(room.left.round(), (room.top + (height - content).max(0.0)).round());
        self.canvas.show(self.corner.x as i32, self.corner.y as i32);
        true
    }

    pub fn draw(&mut self, shore: &mut Shore, fonts: &mut Fonts, theme: Theme, room: Room) {
        let now = Instant::now();
        let is_moving = self.next_scene(Some(shore)).is_some();
        if is_moving || self.life.drawn.is_none() {
            self.life.go_on(now);
        }
        let (left, top) = (room.left, room.top);
        self.top = top;
        let (width, height) = (room.width - left, room.height - top);
        let view = self.life.scene.look;
        let state = (width, height, view);
        if std::mem::take(&mut self.is_changed) && is_moving {
            shore.scene.change();
        }
        if is_moving || self.resting != Some(state) {
            self.resting = Some(state);
            let is_ready = shore.ready.take() == Some(state);
            // Where it stands still, the picture is there.
            if is_moving || !is_ready {
                shore.scene.work_out((width, height), &view, self.life.seconds, self.life.tide);
            }
        }
        let place = [left, top, width, height].map(|side| side as f32);
        let arrived = if shore.scene.is_lively() { self.life.arrived(now) } else { 1.0 };
        shore.scene.show(place, arrived);
        let film_part = self.show_film(shore, now, (width, height), place, theme);

        let has_scene = shore.scene.works();
        let has_heading = self.life.scene.stage == mood::Stage::Land || film_part > 0.0;
        let look = Look { has_heading, width, height, scale: room.scale, has_scene };
        if self.drawn != Some(look) {
            self.drawn = Some(look);
            self.scale = room.scale;
            self.draw_content(fonts, look);
        }
        let content = (self.layout.height * room.scale).round();
        self.corner = Point::new(left.round(), (top + (height - content).max(0.0)).round());
        let whole = place;
        if let Some(texture) = self.canvas.texture().filter(|_| has_scene) {
            self.shade(shore, &view, film_part, place, content);
            let (width, height) = self.canvas.picture_size();
            let place = [self.corner.x as f32, self.corner.y as f32, width as f32, height as f32];
            shore.scene.lay(&[Lay { texture, place, part: [0.0, 0.0, 1.0, 1.0], tint: [1.0; 4] }]);
            self.draw_burst(shore, now, whole);
        } else {
            self.burst = None;
            self.canvas.show(self.corner.x as i32, self.corner.y as i32);
        }
    }

    /// Darkens the picture behind the words, as much as they need.
    fn shade(&mut self, shore: &mut Shore, view: &View, film_part: f32, [left, top, width, height]: [f32; 4], content: f64) {
        let words = (content as f32).min(height);
        let color = shade::color(view);
        let samples = shore.scene.film().map_or(0, |(_, samples)| samples);
        let seed = self.life.scene.seed;
        let part = words / height;
        for (index, samples) in [(0, 0), (1, samples)] {
            let state = (seed, samples, (part * 1000.0) as u32);
            if index == 1 && film_part == 0.0 || self.shades[index].is_some_and(|(drawn, _)| drawn == state) {
                continue;
            }
            if let Some(pixels) = shore.scene.lowest(index == 1, part) {
                self.shades[index] = Some((state, shade::needed(&pixels, color)));
            }
        }
        let [scene, film] = self.shades.map(|shade| shade.map_or(0.85, |(_, strength)| strength));
        let strength = scene + (film - scene) * film_part;
        let above = (height * SHADE_ABOVE as f32).min(height - words);
        let rows = shade::rows(color, strength, above / (above + words));
        shore.scene.shade(&rows, [left, top + height - words - above, width, words + above]);
    }

    /// Lays the traced picture of the scene over the one of the shader once there is one, and has
    /// it and the next one made. Returns how much of it is there.
    fn show_film(&self, shore: &mut Shore, now: Instant, size: (f64, f64), place: [f32; 4], theme: Theme) -> f32 {
        let scene = &self.life.scene;
        let next = mood::next(theme == Theme::Dark);
        if self.is_watched {
            film::want([Some(&**scene), next.as_deref()].into_iter().flatten(), size);
        }
        if let Some(film) = film::newer(scene.seed, shore.scene.film()) {
            shore.scene.take_film(&film, now);
        }
        shore.scene.show_film(scene.seed, place, now)
    }

    /// What is in the empty text box of the to-do list.
    fn entry_hint(&self) -> &'static str {
        if self.has_focus { ADD } else { "Type it here" }
    }

    fn draw_content(&mut self, fonts: &mut Fonts, look: Look) {
        let scale = self.scale;
        let (width, height) = (look.width / scale, look.height / scale);
        let wide = width - 2.0 * layout::margin(width);
        let word_size = (WORD_SIZE * scale) as f32;
        let has_field = self.has_field();
        let has_main = has_field || self.talk == Talk::Danger;
        let buttons = self.buttons();
        (self.has_focus, self.tasks) = match todo::tasks() {
            _ if !self.is_listing => (false, Vec::new()),
            (focus, others) => (focus.is_some(), focus.into_iter().chain(others).collect()),
        };
        let most = layout::most_rows(width, height);
        self.hidden = self.tasks.len().saturating_sub(most);
        self.tasks.truncate(most);
        let names: Vec<Line> =
            buttons.iter().map(|item| fonts.line(&self.button_name(item), word_size)).collect();
        let widths: Vec<f64> = (names.iter().enumerate())
            .map(|(index, name)| {
                f64::from(name.width) / scale
                    + match buttons[index] {
                        Item::Place if name.text.is_empty() => ORB,
                        Item::Place => ORB + 9.0,
                        _ if has_main && index == 0 => 44.0,
                        _ => 0.0,
                    }
            })
            .collect();
        let mut words: Vec<(Line, f64)> = Vec::new();
        let mut said = self.talk().words(&self.life.scene, &self.greeting);
        if !look.has_heading {
            // It speaks of something that cannot be seen yet.
            said.retain(|words| !self.life.scene.says.contains(words));
        }
        if self.is_listing {
            let heading = match todo::left() {
                _ if !self.has_focus => ASK_FOCUS,
                0 => ALL_DONE,
                _ => FOCUS,
            };
            said = vec![heading.to_owned()];
        }
        for (index, text) in said.iter().enumerate() {
            let size = if index == 0 { layout::heading_size(width, height) } else { LINE };
            let pixels = (size * scale) as f32;
            let lines = match index {
                0 => wrapped(&mut self.headings, text, pixels, wide * scale, CLOSER * pixels),
                _ => wrapped(fonts, text, pixels, wide.min(720.0) * scale, 0.0),
            };
            // A name can be longer than a line.
            let whole = lines.into_iter().map(|line| {
                if f64::from(line.width) <= wide * scale { line } else { fitting(fonts_of(index, &mut self.headings, fonts), &line.text, pixels, wide * scale) }
            });
            words.extend(whole.map(|line| (line, size)));
        }
        self.said = said;
        let sizes: Vec<(f64, f64)> = words.iter().map(|(line, size)| (*size, f64::from(line.width) / scale)).collect();
        let size = (SITE_SIZE * scale) as f32;
        let names_of_sites: Vec<Vec<Line>> = (self.sites.iter())
            .map(|site| two_lines(fonts, &site.name, size, (layout::TILE.0 + 16.0) * scale))
            .collect();
        let has_second = names_of_sites.iter().any(|lines| lines.len() > 1);
        let tile = layout::TILE.1 + if has_second { layout::SECOND_LINE } else { 0.0 };
        self.layout = Layout::new(width, (self.sites.len(), tile), &sizes, self.is_listing.then_some((self.tasks.len(), self.has_focus)), has_field, has_main, &widths);
        let area = self.layout.field.map(|field| self.text_area(field));
        let (hint, target) = (self.entry_hint(), self.target());
        let layout = &self.layout;
        let canvas = &mut self.canvas;
        canvas.begin(look.width as u32, (layout.height * scale).round() as u32);
        if !look.has_scene {
            canvas.fill(&Rect::new(0.0, 0.0, look.width, layout.height * scale), INK);
        }

        for ((line, size), baseline) in words.iter().zip(&layout.lines) {
            canvas.text(line, (size * scale) as f32, (layout.margin * scale, baseline * scale), PAPER);
        }

        for (index, (task, (row, remove))) in self.tasks.iter().zip(&layout.rows).enumerate() {
            let on = self.hovered.and_then(|hovered| hovered.checked_sub(FIRST_ROW + 2 * index));
            let is_focus = self.has_focus && index == 0;
            let fonts = if is_focus { &mut self.headings } else { &mut *fonts };
            let is_taken = target.is_some() && self.drag.as_ref().is_some_and(|drag| drag.id == task.id);
            let strength = if is_taken { 0.3 } else { 1.0 };
            draw_task(canvas, fonts, task, (*row, *remove), (on == Some(0), on == Some(1)), (is_focus, strength), scale);
        }
        if let (true, Some(place), Some(area)) = (self.is_listing, layout.field, area) {
            let baseline = place.center().y + WORD_SIZE * 0.35;
            if self.field.text().is_empty() {
                canvas.text(&fonts.line(hint, word_size), word_size, ((place.x0 + ENTRY) * scale, baseline * scale), PAPER.with_alpha(0.85));
            }
            dots(canvas, (place.x0, place.x1, baseline + 5.5), if self.is_typing { 1.0 } else { 0.55 }, scale);
            let clear = Colors { field: PAPER.with_alpha(0.0), text: PAPER, selection: CORAL, ..*strip::colors(Theme::Dark) };
            strip::draw_field(canvas, fonts, &self.field, area, self.is_typing, scale * ENTRY_SCALE, &clear);
        }
        if let (Some((_, top)), Some(drag)) = (target, &self.drag)
            && let Some(index) = self.tasks.iter().position(|task| task.id == drag.id)
        {
            let (row, remove) = layout.rows[index];
            let line = Rect::new(row.x0, top - 1.5, remove.x1, top + 1.5);
            canvas.fill(&rounded(line, 1.5, scale), CORAL);
            let by = Vec2::new(0.0, drag.at.y - drag.from.y);
            let plate = Rect::new(row.x0 - 8.0, row.y0, remove.x1, row.y1) + by;
            lift(canvas, plate, 12.0, scale);
            canvas.fill(&rounded(plate, 12.0, scale), INK.with_alpha(0.94));
            let is_focus = self.has_focus && index == 0;
            let fonts = if is_focus { &mut self.headings } else { &mut *fonts };
            draw_task(canvas, fonts, &self.tasks[index], (row + by, remove + by), (false, false), (is_focus, 1.0), scale);
        }
        if let (1.., Some(place)) = (self.hidden, layout.buttons.last().filter(|_| self.is_listing)) {
            let line = fonts.line(&more(self.hidden), word_size);
            canvas.text(&line, word_size, ((place.x1 + 26.0) * scale, (place.center().y + WORD_SIZE * 0.35) * scale), PAPER.with_alpha(0.85));
        }

        if let (false, Some(place), Some(area)) = (self.is_listing, layout.field, area) {
            let radius = 22.0;
            lift(canvas, place, radius, scale);
            canvas.fill(&rounded(place, radius, scale), if self.is_typing { CORAL } else { INK });
            canvas.fill(&rounded(place.inset(-2.0), radius - 2.0, scale), PAPER);
            if self.field.text().is_empty() {
                let size = (strip::TEXT_SIZE * FIELD_SCALE * scale) as f32;
                let left = (area.x0 + 8.0) * FIELD_SCALE;
                let room = ((area.x1 - 8.0) * FIELD_SCALE - left) * scale;
                let hint = if f64::from(fonts.line(HINT, size).width) <= room { HINT } else { SHORT_HINT };
                let line = fitting(fonts, hint, size, room);
                let baseline = place.center().y + strip::TEXT_SIZE * FIELD_SCALE * 0.36;
                canvas.text(&line, size, (left * scale, baseline * scale), FAINT);
            }
            let clear = Colors {
                field: PAPER.with_alpha(0.0),
                text: INK,
                selection: Color::from_rgb8(0xf8, 0xc9, 0xb5),
                ..*strip::colors(Theme::Light)
            };
            strip::draw_field(canvas, fonts, &self.field, area, self.is_typing, scale * FIELD_SCALE, &clear);
        }

        for (index, (name, place)) in names.iter().zip(&layout.buttons).enumerate() {
            let is_hovered = self.hovered == Some(FIRST_BUTTON + index);
            let mut left = place.center().x * scale - f64::from(name.width) / 2.0;
            let baseline = place.center().y + WORD_SIZE * 0.35;
            if buttons[index] == Item::Place {
                draw_orb(canvas, Point::new(place.x0 + ORB / 2.0, place.center().y), &self.life.scene.look, is_hovered, scale);
                left = place.x1 * scale - f64::from(name.width);
                if !name.text.is_empty() {
                    dots(canvas, (left / scale, place.x1, baseline + 5.5), if is_hovered { 1.0 } else { 0.55 }, scale);
                }
            } else if has_main && index == 0 {
                let back = if is_hovered { DARK_CORAL } else { CORAL };
                canvas.fill(&rounded(*place, if has_field { 15.0 } else { PILL_HEIGHT / 2.0 }, scale), back);
            } else {
                dots(canvas, (place.x0, place.x1, baseline + 5.5), if is_hovered { 1.0 } else { 0.55 }, scale);
            }
            canvas.text(name, word_size, (left, baseline * scale), PAPER);
        }

        for (index, ((site, place), names)) in self.sites.iter().zip(&layout.sites).zip(&names_of_sites).enumerate() {
            draw_site(canvas, fonts, (site, names), *place, self.hovered == Some(index), scale);
        }

        let size = (NOTE_SIZE * scale) as f32;
        let note = fitting(fonts, NOTE, size, wide * scale);
        canvas.text(&note, size, (layout.margin * scale, layout.note * scale), PAPER);
        canvas.finish();
    }
}

/// A dotted line, as on the welcome page.
fn dots(canvas: &mut Canvas, (left, right, top): (f64, f64, f64), strength: f32, scale: f64) {
    for dot in 0..((right - left + 2.0) / 4.0) as usize {
        let left = left + dot as f64 * 4.0;
        canvas.fill(&rounded(Rect::new(left, top, left + 2.0, top + 2.0), 1.0, scale), PAPER.with_alpha(strength));
    }
}

/// A little world in the light of the scene.
fn draw_orb(canvas: &mut Canvas, center: Point, view: &View, is_hovered: bool, scale: f64) {
    let color = |[red, green, blue]: [f32; 3]| Color::new([red, green, blue, 1.0]);
    let circle = |radius: f64| rounded(Rect::from_center_size(center, (2.0 * radius, 2.0 * radius)), radius, scale);
    let radius = ORB / 2.0 - 2.0;
    for step in 0..4 {
        canvas.fill(&circle(radius + 1.0 + f64::from(step) * 1.5), color(view.sun()).with_alpha(if is_hovered { 0.16 } else { 0.08 }));
    }
    canvas.fill(&circle(radius), PAPER);
    canvas.clip_to(&circle(radius - 1.5));
    let (left, right) = (center.x - radius, center.x + radius);
    for (top, paint) in [(-radius, view.high()), (-radius * 0.35, view.low()), (radius * 0.15, view.rgb(DEEP)), (radius * 0.6, view.rgb(SHALLOW))] {
        canvas.fill(&scaled(Rect::new(left, center.y + top, right, center.y + radius), scale), color(paint));
    }
    canvas.unclip();
}

/// How many lines of the to-do list there is no room for.
fn more(count: usize) -> String {
    format!("and {count} more")
}

#[expect(clippy::too_many_arguments)]
fn draw_task(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    task: &Task,
    (row, remove): (Rect, Rect),
    (is_hovered, is_on_remove): (bool, bool),
    (is_focus, strength): (bool, f32),
    scale: f64,
) {
    let paper = |part: f32| PAPER.with_alpha(part * strength);
    let text_size = if is_focus { FOCUS_SIZE } else { WORD_SIZE };
    let middle = row.center().y;
    let circle = Rect::from_center_size((row.x0 + 10.0, middle), (19.0, 19.0));
    let path = |points: &[(f64, f64)], center: Point| {
        let mut path = BezPath::new();
        for (index, (x, y)) in points.iter().enumerate() {
            let point = Point::new((center.x + x) * scale, (center.y + y) * scale);
            if index == 0 { path.move_to(point) } else { path.line_to(point) }
        }
        path
    };
    let is_done = task.done.is_some();
    if is_done {
        canvas.fill(&rounded(circle, 9.5, scale), paper(1.0));
        canvas.stroke(&path(&[(-4.0, 0.3), (-1.2, 3.2), (4.2, -3.0)], circle.center()), 1.8 * scale, INK);
    } else {
        canvas.fill(&rounded(circle, 9.5, scale), paper(if is_hovered { 0.35 } else { 0.0 }));
        canvas.stroke(&rounded(circle.inset(-0.8), 8.7, scale).to_path(0.1), 1.6 * scale, paper(1.0));
    }
    let size = (text_size * scale) as f32;
    let baseline = middle + text_size * 0.35;
    let left = row.x0 + ENTRY;
    let line = fitting(fonts, &task.text, size, (row.x1 - left - 6.0) * scale);
    canvas.text(&line, size, (left * scale, baseline * scale), paper(if is_done { 0.8 } else { 1.0 }));
    if is_done {
        let through = Rect::new(left, middle, left + f64::from(line.width) / scale, middle + 1.3);
        canvas.fill(&scaled(through, scale), paper(0.8));
    }
    let cross_strength = if is_on_remove { 1.0 } else { 0.5 };
    for cross in [[(-4.0, -4.0), (4.0, 4.0)], [(4.0, -4.0), (-4.0, 4.0)]] {
        canvas.stroke(&path(&cross, remove.center()), 1.5 * scale, paper(cross_strength));
    }
}

/// A soft shadow, so that a box stays clear in front of anything.
fn lift(canvas: &mut Canvas, place: Rect, radius: f64, scale: f64) {
    for step in 0..6 {
        let out = 1.0 + 2.0 * f64::from(step);
        let shadow = place.inset(out) + Vec2::new(0.0, 3.0);
        canvas.fill(&rounded(shadow, radius + out, scale), Color::BLACK.with_alpha(0.035));
    }
}

fn draw_site(canvas: &mut Canvas, fonts: &mut Fonts, (site, names): (&Site, &[Line]), place: Rect, is_hovered: bool, scale: f64) {
    // It comes a bit closer to the mouse.
    let side = if is_hovered { 56.0 } else { 52.0 };
    let center = Point::new(place.center().x, place.y0 + 28.0);
    let square = Rect::from_center_size(center, (side, side));
    lift(canvas, square, 15.0, scale);
    canvas.fill(&rounded(square, 15.0, scale), if site.is_light { INK } else { PAPER });
    if let Some(icon) = &site.icon {
        let corner = Rect::from_center_size(center, (ICON, ICON));
        // Many have a ground of their own, with sharp corners.
        canvas.clip_to(&rounded(corner, 7.0, scale));
        // On whole pixels it stays sharp.
        canvas.image(icon, ((corner.x0 * scale).round(), (corner.y0 * scale).round()));
        canvas.unclip();
    } else {
        let letter: String = site.host.chars().take(1).flat_map(char::to_uppercase).collect();
        let size = (22.0 * scale) as f32;
        let line = fonts.line(&letter, size);
        let left = center.x * scale - f64::from(line.width) / 2.0;
        canvas.text(&line, size, (left, (center.y + 8.0) * scale), CORAL);
    }
    let size = (SITE_SIZE * scale) as f32;
    for (index, name) in names.iter().enumerate() {
        let left = place.center().x * scale - f64::from(name.width) / 2.0;
        let baseline = place.y0 + layout::TILE.1 - 7.0 + index as f64 * layout::SECOND_LINE;
        canvas.text(name, size, (left, baseline * scale), PAPER);
    }
}

/// One or two lines, and only what does not fit on those is cut off.
fn two_lines(fonts: &mut Fonts, text: &str, size: f32, width: f64) -> Vec<Line> {
    let mut lines = wrapped(fonts, text, size, width, 0.0);
    if lines.len() > 2 {
        let rest: Vec<&str> = lines[1..].iter().map(|line| line.text.as_str()).collect();
        let rest = rest.join(" ");
        lines.truncate(1);
        lines.push(fonts.line(&rest, size));
    }
    lines.into_iter().map(|line| fitting(fonts, &line.text, size, width)).collect()
}

/// A line that is not wider than this, if need be with its end cut off.
fn fitting(fonts: &mut Fonts, text: &str, size: f32, width: f64) -> Line {
    let line = fonts.line(text, size);
    if f64::from(line.width) <= width {
        return line;
    }
    let end = line.position(width as f32, text.len());
    let mut kept: Vec<char> = text[..end].chars().collect();
    loop {
        let start: String = kept.iter().collect();
        let line = fonts.line(&format!("{}…", start.trim_end()), size);
        if f64::from(line.width) <= width || kept.pop().is_none() {
            return line;
        }
    }
}

/// As many lines as the text needs, with its letters this much further apart.
fn wrapped(fonts: &mut Fonts, text: &str, size: f32, width: f64, apart: f32) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for word in text.split(' ') {
        let longer = lines.last().map(|line| fonts.line(&format!("{} {word}", line.text), size).spaced(apart));
        match (lines.last_mut(), longer) {
            (Some(last), Some(longer)) if f64::from(longer.width) <= width => *last = longer,
            _ => lines.push(fonts.line(word, size).spaced(apart)),
        }
    }
    lines
}

/// Those of the heading for the first words, and the usual ones for others.
fn fonts_of<'a>(index: usize, headings: &'a mut Fonts, others: &'a mut Fonts) -> &'a mut Fonts {
    if index == 0 { headings } else { others }
}

fn talk_now(asks: bool) -> Talk {
    match mood::said() {
        Some(Said::Something) => Talk::Scene,
        Some(Said::Danger) => Talk::Danger,
        None if asks => Talk::Asks,
        None => Talk::Quiet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_have_short_names() {
        let site = |url: &str, title, host: &str| Site::new(url.into(), title, host.into()).name;
        assert_eq!(site("https://github.com/", "GitHub · Change is constant", "github.com"), "GitHub");
        assert_eq!(site("https://mail.google.com/mail/u/0/", "Inbox (3) - someone - Gmail", "mail.google.com"), "Inbox (3) - someone - Gmail");
        assert_eq!(site("https://en.wikipedia.org/wiki/Main_Page", "Wikipedia, the free encyclopedia", "en.wikipedia.org"), "Wikipedia, the free encyclopedia");
        assert_eq!(site("https://www.a.test/", "The best site there is today", "www.a.test"), "a.test");
        assert_eq!(site("https://a.test/mail", "Mail", "a.test"), "Mail");
        assert_eq!(site("https://a.test/mail", "", "a.test"), "a.test");
    }

    #[test]
    fn greets_by_name() {
        mood::answer("camping", false);
        let scene = mood::scene(false);
        let one = |name: Option<&str>, arrival: Option<&str>| Greeting {
            hello: hello(20),
            name: name.map(str::to_owned),
            arrival: arrival.map(str::to_owned),
        };
        let (known, unknown) = (one(Some("Ada"), None), one(None, None));
        assert_eq!(Talk::Asks.words(&scene, &known), ["Good evening, Ada. How are you feeling?"]);
        assert_eq!(Talk::Asks.words(&scene, &unknown), ["Good evening. How are you feeling?"]);
        assert_eq!(Talk::Quiet.words(&scene, &known), ["Good evening, Ada."]);
        assert!(Talk::Quiet.words(&scene, &unknown).is_empty());
        assert_eq!(Talk::Scene.words(&scene, &known), ["Good evening, Ada.", "Tent up, fire going."]);
        assert_eq!(Talk::Scene.words(&scene, &unknown), ["Tent up, fire going."]);
        assert_eq!(Talk::Arrived.words(&scene, &one(None, Some("Already on: dark colors."))), ["Good evening.", "Already on: dark colors."]);
        assert_eq!(Talk::Arrived.words(&scene, &one(Some("Ada"), Some(""))), ["Good evening, Ada."]);
        assert_eq!(Talk::Place.words(&scene, &known), ["Where do you prefer to work?"]);
        assert_eq!(Talk::Danger.words(&scene, &one(Some("Ada"), Some("x"))), HELP);
        assert_eq!([3, 4, 11, 12, 17, 18].map(hello), ["Good evening", "Good morning", "Good morning", "Good afternoon", "Good afternoon", "Good evening"]);
        mood::forget();
    }

    #[test]
    fn long_names_are_cut() {
        let mut fonts = Fonts::new();
        let long = "A name that is much too long for this ".repeat(4);
        let line = fitting(&mut fonts, &long, 12.0, 100.0);
        assert!(line.width <= 100.0 && line.width > 60.0, "{}", line.width);
        assert_eq!(
            fitting(&mut fonts, "Short", 12.0, 100.0).width,
            fonts.line("Short", 12.0).width
        );
    }
}
