//! A small figure that lives at the bottom of the window. It runs while a page loads, looks at the
//! mouse now and then, naps when nobody is there, and is happy about a click.
//!
//! It must never cost a page anything. So it is made on a thread of its own and only after the first
//! page has loaded, each of its pictures is drawn there too, and while it stands or naps there are no
//! pictures and no timers at all. Nothing of it reaches a page, and pages cannot see that it is there.

use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use glow::HasContext;
use sanderling_sculpt::{Act, CHARACTERS, COMMON_MOVES, Easel, Pose, SANDERLING, Scene, Sculpture};
use servo::{DevicePoint, EventLoopWaker, RenderingContext, WindowRenderingContext};

use crate::overlay::Room;

/// Who it is when people first meet it: our choice of the three.
const CHARACTER: &str = "mischievous";
/// How long its scene at rest is, and that of its nap, in seconds. Where one ends, it begins again,
/// so the figure can stop there without a jump.
const SCENE: f32 = 9.0;
const NAP_SCENE: f32 = 4.2;
/// It is seen from the front, without the sand of its own scene.
const CAMERA: &str = "camera 0 .95 3.9 to 0 .6 0 lens 26\n";
/// How fine its surface is. More cannot be seen in this size.
const DETAIL: usize = 48;

/// How large its picture is, in pixels of a screen without scaling, as all lengths here.
const SIZE: f64 = 140.0;
/// How far the picture ends from the right edge, where pages have their scroll bar.
const MARGIN: f64 = 14.0;
/// How much of the picture is below the window, because there is nothing under the feet.
const SUNK: f64 = 0.11;
/// Where the feet are in the picture, from the top.
const FEET: f32 = 0.835;
/// It would cover too much of a smaller page.
const SMALLEST_ROOM: (f64, f64) = (420.0, 300.0);

const FRAME: Duration = Duration::from_millis(33);
/// Most pages are there sooner, and nobody wants it to twitch for each of them.
const RUNS_AFTER: Duration = Duration::from_millis(300);
/// Some pages never finish.
const RUNS_FOR: Duration = Duration::from_secs(12);
/// A page that loads again by itself while the user is away is no reason to run.
const WATCHED_FOR: Duration = Duration::from_secs(30);
const NAPS_AFTER: Duration = Duration::from_secs(180);
/// How often it acts out its scene for somebody who is there.
const PLAYS_EVERY: Duration = Duration::from_secs(60);
const GLANCES_EVERY: Duration = Duration::from_secs(9);
/// As long as `Act::Look` is, so that it ends where it began.
const GLANCES_FOR: Duration = Duration::from_millis(3400);
const CHEERS_FOR: Duration = Duration::from_millis(1600);
const NUDGES_FOR: Duration = Duration::from_millis(3600);
/// In a second.
///
/// As fast as its feet go back, so that they do not slide: `Sculpture::speed` in the size above.
const SPEED: f64 = 233.0;
const TURN: f32 = 480.0;
/// How it stands: turned a little towards the page.
const AT_HOME: f32 = -35.0;
/// How it runs, seen from the side.
const SIDEWAYS: f32 = 78.0;

/// What there is to know at one moment.
#[derive(Clone, Copy, Debug)]
pub struct World {
    pub now: Instant,
    pub is_loading: bool,
    /// Whether the window is in front, so that somebody can see it.
    pub is_seen: bool,
    pub reduces_motion: bool,
    /// Whether the processor draws the window, as without a graphics card. A page that loads needs it
    /// more then, so the figure does not run meanwhile.
    pub is_weak: bool,
    /// The last click or key.
    pub last_input: Option<Instant>,
    /// Where the mouse is from it, each from -1 to 1, to the right and up.
    pub mouse: Option<(f32, f32)>,
    /// How far it can run from its corner.
    pub room: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Standing,
    Glancing,
    Running,
    Napping,
    Cheering,
    /// Runs to the middle and wants to be noticed.
    Nudging,
}

/// Decides what the figure does. It knows nothing of windows and threads.
pub struct Mind {
    doing: Doing,
    since: Instant,
    /// How far it is from its corner.
    away: f64,
    runs_left: bool,
    heading: f32,
    acts: [f32; Act::COUNT],
    energy: f32,
    look: (f32, f32),
    /// Its own time, which stands still while it does.
    clock: f32,
    stepped_at: Instant,
    loads_since: Option<Instant>,
    mouse: Option<(f32, f32)>,
    used_at: Instant,
    played_at: Instant,
    plays: bool,
    glanced_at: Option<Instant>,
    has_new_mouse: bool,
}

impl Mind {
    pub fn new(now: Instant) -> Self {
        Self {
            doing: Doing::Standing,
            since: now,
            away: 0.0,
            runs_left: true,
            heading: AT_HOME,
            acts: Pose::only(Act::Rest),
            energy: 0.0,
            look: (0.0, 0.0),
            clock: 0.0,
            stepped_at: now,
            loads_since: None,
            mouse: None,
            used_at: now,
            played_at: now,
            plays: false,
            glanced_at: None,
            has_new_mouse: false,
        }
    }

    pub fn cheer(&mut self, now: Instant) {
        self.used_at = now;
        self.start(Doing::Cheering, now);
    }

    /// The same when it is on its way already, so it can be called again and again.
    pub fn nudge(&mut self, now: Instant) {
        if self.doing != Doing::Nudging {
            self.start(Doing::Nudging, now);
        }
    }

    fn start(&mut self, doing: Doing, now: Instant) {
        self.doing = doing;
        self.since = now;
    }

    /// Goes on to this moment. Returns when to come again: never while it stands.
    pub fn step(&mut self, world: &World) -> Option<Instant> {
        let now = world.now;
        let passed = now.saturating_duration_since(self.stepped_at).as_secs_f64();
        // After standing still it goes on where it was.
        let passed = passed.min(0.1);
        self.stepped_at = now;
        if let Some(used) = world.last_input {
            self.used_at = self.used_at.max(used);
        }
        if world.mouse.is_some() && world.mouse != self.mouse {
            self.used_at = now;
            self.has_new_mouse = !world.is_weak;
        }
        self.mouse = world.mouse;
        self.loads_since = match world.is_loading && !world.is_weak {
            true => self.loads_since.or(Some(now)),
            false => None,
        };
        if !world.is_seen || world.reduces_motion {
            self.stand_still(world.reduces_motion, now);
            return None;
        }
        self.decide(now);
        // While it stands, its own time does too.
        self.plays = !world.is_weak && now >= self.played_at + PLAYS_EVERY;
        if !self.is_still() || self.plays {
            self.go(world, passed.max(0.001) as f32);
        }
        if !self.is_still() {
            return Some(now + FRAME);
        }
        // Until the page takes long enough to run for, or nobody has been there for a while.
        let runs_at = (self.loads_since.map(|since| since + RUNS_AFTER)).filter(|at| *at > now);
        let naps_at = (self.doing == Doing::Standing).then(|| self.used_at + NAPS_AFTER);
        let plays_at = (self.doing == Doing::Standing && !world.is_weak)
            .then(|| self.played_at + PLAYS_EVERY);
        runs_at.into_iter().chain(naps_at).chain(plays_at).min()
    }

    /// At once in its corner, without a way there.
    fn stand_still(&mut self, always: bool, now: Instant) {
        if always || self.doing != Doing::Napping {
            self.start(Doing::Standing, now);
        }
        self.away = 0.0;
        self.heading = AT_HOME;
        self.acts = self.wanted_acts();
        self.energy = 0.0;
        self.look = (0.0, 0.0);
        self.clock = 0.0;
    }

    fn decide(&mut self, now: Instant) {
        let lasting = now.saturating_duration_since(self.since);
        let is_over = match self.doing {
            Doing::Cheering => lasting >= CHEERS_FOR,
            Doing::Nudging => lasting >= NUDGES_FOR,
            _ => true,
        };
        if !is_over {
            return;
        }
        let unused = now.saturating_duration_since(self.used_at);
        let runs = self.loads_since.is_some_and(|since| {
            let loading = now.saturating_duration_since(since);
            loading >= RUNS_AFTER && loading < RUNS_FOR && unused < WATCHED_FOR
        });
        let wanted = if runs {
            Doing::Running
        } else if self.away > 0.0 {
            // On its way home.
            Doing::Standing
        } else if unused >= NAPS_AFTER {
            Doing::Napping
        } else if self.doing == Doing::Glancing && lasting < GLANCES_FOR {
            Doing::Glancing
        } else if self.has_new_mouse
            // Not in the middle of its scene.
            && (self.clock == 0.0 || self.doing == Doing::Glancing)
            && matches!(self.doing, Doing::Standing | Doing::Glancing)
            && self.glanced_at.is_none_or(|at| now >= at + GLANCES_EVERY)
        {
            self.glanced_at = Some(now);
            Doing::Glancing
        } else {
            Doing::Standing
        };
        self.has_new_mouse = false;
        if wanted != self.doing {
            if wanted == Doing::Running {
                self.runs_left = self.away <= 0.0 || self.runs_left;
            }
            self.start(wanted, now);
        }
    }

    /// Where it has to get to, if it is not there yet.
    fn goal(&mut self, room: f64) -> Option<f64> {
        let goal = match self.doing {
            Doing::Running => {
                if self.away >= room {
                    self.runs_left = false;
                } else if self.away <= 0.0 {
                    self.runs_left = true;
                }
                if self.runs_left { room } else { 0.0 }
            }
            Doing::Nudging => room / 2.0,
            // Where it is.
            Doing::Cheering => return None,
            _ => 0.0,
        };
        (goal != self.away).then_some(goal)
    }

    fn act(&self) -> Act {
        match self.doing {
            Doing::Standing => Act::Rest,
            Doing::Glancing => Act::Look,
            Doing::Running => Act::Run,
            Doing::Napping => Act::Nap,
            Doing::Cheering => Act::Cheer,
            Doing::Nudging => Act::Nudge,
        }
    }

    fn wanted_acts(&self) -> [f32; Act::COUNT] {
        Pose::only(self.act())
    }

    fn go(&mut self, world: &World, passed: f32) {
        let room = world.room.max(0.0);
        self.away = self.away.min(room);
        let goal = self.goal(room);
        let heading = match (goal, self.doing) {
            (Some(goal), _) if goal > self.away => -SIDEWAYS,
            (Some(_), _) => SIDEWAYS,
            (None, Doing::Cheering | Doing::Nudging) => 0.0,
            (None, _) => AT_HOME,
        };
        self.heading = towards(self.heading, heading, TURN * passed);
        let mut acts = self.wanted_acts();
        if let Some(goal) = goal {
            acts = Pose::only(Act::Run);
            // Only once it has turned most of the way.
            if (self.heading - heading).abs() < 60.0 {
                let step = SPEED * f64::from(passed);
                self.away += (goal - self.away).clamp(-step, step);
            }
        }
        // Back from something else it just stands, and its scene waits for its own time. What it
        // did last is seen alone for a moment, so nobody sees its clock go back.
        let is_back = self.doing == Doing::Standing && goal.is_none();
        if is_back && self.acts[Act::Rest as usize] == 0.0 {
            self.clock = 0.0;
            self.played_at = world.now;
            self.plays = false;
        }
        for (act, wanted) in self.acts.iter_mut().zip(acts) {
            *act = towards(*act, wanted, passed / 0.25);
        }
        let scene = if self.doing == Doing::Napping { NAP_SCENE } else { SCENE };
        let before = self.clock % scene;
        let waits = is_back && self.clock == 0.0 && !self.plays;
        if !waits {
            self.clock += passed;
        } else if self.is_settled() {
            self.energy = 0.0;
            return;
        }
        let is_over = self.clock % scene < before;
        // It breathes out before the end of its scene.
        let is_quiet = goal.is_none()
            && matches!(self.doing, Doing::Standing | Doing::Napping)
            && (self.clock % scene > scene - 0.6 || self.clock == 0.0);
        self.energy = towards(self.energy, if is_quiet { 0.0 } else { 0.5 }, passed * 1.8);
        let look = match self.doing {
            Doing::Glancing => world.mouse.unwrap_or_default(),
            _ => (0.0, 0.0),
        };
        self.look.0 = towards(self.look.0, look.0, passed * 3.5);
        self.look.1 = towards(self.look.1, look.1, passed * 3.5);
        if is_over && self.is_settled() {
            self.clock = 0.0;
            self.energy = 0.0;
            self.played_at = world.now;
        }
    }

    fn is_still(&self) -> bool {
        self.clock == 0.0 && self.energy == 0.0 && self.is_settled()
    }

    /// Where it belongs, with nothing to do but its own scene.
    fn is_settled(&self) -> bool {
        matches!(self.doing, Doing::Standing | Doing::Napping)
            && self.away == 0.0
            && self.heading == AT_HOME
            && self.look == (0.0, 0.0)
            && self.acts == self.wanted_acts()
    }

    fn pose(&self) -> Pose {
        Pose {
            time: self.clock,
            acts: self.acts,
            energy: self.energy,
            look: self.look,
            heading: self.heading,
            ..Pose::default()
        }
    }
}

fn towards(from: f32, to: f32, step: f32) -> f32 {
    from + (to - from).clamp(-step, step)
}

struct Order {
    pose: Pose,
    /// How far it is from its corner.
    away: f64,
    /// In pixels of the screen.
    side: usize,
    /// Those of an earlier picture, to save new memory.
    pixels: Vec<u8>,
}

struct Picture {
    away: f64,
    side: usize,
    pixels: Vec<u8>,
}

pub struct Companion {
    mind: Mind,
    /// It ends once nobody can send anymore.
    orders: Sender<Order>,
    pictures: Receiver<Picture>,
    is_drawing: bool,
    /// Whether what it does has changed since the last order.
    is_stale: bool,
    due: Option<Instant>,
    shown: Option<Picture>,
    spare: Vec<u8>,
    side: usize,
    is_weak: bool,
    paint: Paint,
}

impl Companion {
    pub fn new(window: Rc<WindowRenderingContext>, waker: Box<dyn EventLoopWaker>) -> Self {
        let (orders, ordered) = channel::<Order>();
        let (sender, pictures) = channel();
        // Without a thread there is nobody to draw it, and then it does not show.
        let _ = thread::Builder::new()
            .name("Companion".into())
            .spawn(move || draw_orders(&ordered, &sender, &*waker));
        Self {
            mind: Mind::new(Instant::now()),
            orders,
            pictures,
            is_drawing: false,
            is_stale: true,
            due: None,
            shown: None,
            spare: Vec::new(),
            side: 0,
            is_weak: has_no_card(&window),
            paint: Paint::new(window),
        }
    }

    pub fn cheer(&mut self) {
        self.mind.cheer(Instant::now());
        self.due = Some(Instant::now());
    }

    pub fn nudge(&mut self) {
        self.mind.nudge(Instant::now());
        self.due = Some(Instant::now());
    }

    pub fn is_weak(&self) -> bool {
        self.is_weak
    }

    /// Returns when to come again, and whether the window has to be drawn again.
    pub fn tick(&mut self, world: &World, scale: f64) -> (Option<Instant>, bool) {
        let mut has_new = false;
        match self.pictures.try_recv() {
            Ok(picture) => {
                let old = self.shown.replace(picture);
                self.spare = old.map_or_else(Vec::new, |old| old.pixels);
                self.is_drawing = false;
                has_new = true;
            }
            Err(TryRecvError::Empty) => {}
            // The thread could not make it, and nothing is going to change that.
            Err(TryRecvError::Disconnected) => return (None, false),
        }
        let side = (SIZE * scale).round() as usize;
        self.is_stale |= side != std::mem::replace(&mut self.side, side);
        // In between it only looks whether something begins. What it does goes on with its pictures.
        if self.due.is_none_or(|due| world.now >= due) || self.mind.is_still() {
            let before = (self.mind.doing, self.mind.is_still());
            let next = self.mind.step(world);
            let after = (self.mind.doing, self.mind.is_still());
            self.is_stale |= before != after || !after.1;
            self.due = next;
        } else if !world.is_seen || world.reduces_motion {
            self.due = self.mind.step(world);
            self.is_stale = true;
        }
        if self.is_stale && !self.is_drawing {
            let order = Order {
                pose: self.mind.pose(),
                away: self.mind.away,
                side,
                pixels: std::mem::take(&mut self.spare),
            };
            if self.orders.send(order).is_ok() {
                self.is_drawing = true;
                self.is_stale = false;
            }
        }
        (self.due, has_new)
    }

    /// Where its picture is on the window: its left and top, in pixels of the screen.
    fn place(picture: &Picture, room: Room) -> (f64, f64) {
        let side = picture.side as f64;
        let left = room.width - (MARGIN + picture.away) * room.scale - side;
        (left.round(), (room.height - side * (1.0 - SUNK)).round())
    }

    /// Whether a point of the window is on the figure itself, and not only on its picture.
    pub fn contains(&self, point: DevicePoint, room: Room) -> bool {
        let Some(picture) = &self.shown else {
            return false;
        };
        let (left, top) = Self::place(picture, room);
        let (x, y) = (f64::from(point.x) - left, f64::from(point.y) - top);
        let side = picture.side as f64;
        if !(0.0..side).contains(&x) || !(0.0..side).contains(&y) {
            return false;
        }
        // Its shadow is never so dark.
        picture.pixels[(y as usize * picture.side + x as usize) * 4 + 3] > 127
    }

    /// Where the mouse is from it, for `World`.
    pub fn mouse_from(&self, point: DevicePoint, room: Room) -> Option<(f32, f32)> {
        if point.x < 0.0 || point.y < 0.0 {
            return None;
        }
        let side = SIZE * room.scale;
        let middle = (room.width - MARGIN * room.scale - side / 2.0, room.height - side / 2.0);
        let (x, y) = (f64::from(point.x) - middle.0, middle.1 - f64::from(point.y));
        let part = |v: f64, whole: f64| (v / whole.max(1.0)).clamp(-1.0, 1.0) as f32;
        Some((part(x, room.width * 0.4), part(y, room.height * 0.5)))
    }

    pub fn room_to_run(room: Room) -> f64 {
        ((room.width - room.left) / room.scale - SIZE - 2.0 * MARGIN).max(0.0)
    }

    pub fn fits(room: Room) -> bool {
        (room.width - room.left) / room.scale >= SMALLEST_ROOM.0
            && (room.height - room.top) / room.scale >= SMALLEST_ROOM.1
    }

    pub fn draw(&mut self, room: Room) {
        if let Some(picture) = &self.shown {
            self.paint.draw(picture, Self::place(picture, room));
        }
    }
}

/// Whether the processor does the work of a graphics card. `SANDERLING_COMPANION_RUNS=1` is for trying
/// the figure on such a computer.
fn has_no_card(window: &WindowRenderingContext) -> bool {
    if std::env::var_os("SANDERLING_COMPANION_RUNS").is_some() || window.make_current().is_err() {
        return false;
    }
    // SAFETY: the context is current.
    let name = unsafe { window.glow_gl_api().get_parameter_string(glow::RENDERER) };
    is_processor(&name)
}

fn is_processor(renderer: &str) -> bool {
    let name = renderer.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "swiftshader", "basic render", "software"]
        .iter()
        .any(|word| name.contains(word))
}

/// What the thread does.
fn draw_orders(orders: &Receiver<Order>, pictures: &Sender<Picture>, waker: &dyn EventLoopWaker) {
    let Ok(scene) = Scene::parse(&text()) else {
        return;
    };
    let figure = Sculpture::new(scene, DETAIL);
    let mut easel = Easel::default();
    while let Ok(mut order) = orders.recv() {
        let side = order.side;
        order.pixels.resize(side * side * 4, 0);
        figure.draw(&mut easel, &mut order.pixels, side, side, &order.pose);
        add_shadow(&mut order.pixels, side);
        let picture = Picture { away: order.away, side, pixels: order.pixels };
        if pictures.send(picture).is_err() {
            return;
        }
        waker.wake();
    }
}

/// The figure without what its own scene has around it.
fn text() -> String {
    let is_around = |line: &&str| !line.starts_with("ground ") && !line.starts_with("camera ");
    let mut text: String = (SANDERLING.lines().filter(is_around)).flat_map(|line| [line, "\n"]).collect();
    text.push_str(CAMERA);
    text.push_str(COMMON_MOVES);
    for (name, moves) in CHARACTERS {
        if name == CHARACTER {
            text.push_str(moves);
        }
    }
    text
}

/// A soft one under its feet, behind everything else.
fn add_shadow(pixels: &mut [u8], side: usize) {
    let whole = side as f32;
    for y in (whole * (FEET - 0.09)) as usize..((whole * (FEET + 0.09)) as usize).min(side) {
        for x in 0..side {
            let across = (x as f32 / whole - 0.5) / 0.3;
            let down = (y as f32 / whole - FEET) / 0.055;
            let dark = (1.0 - across * across - down * down).max(0.0);
            let alpha = &mut pixels[(y * side + x) * 4 + 3];
            let free = f32::from(255 - *alpha) / 255.0;
            *alpha += (dark * dark * 70.0 * free) as u8;
        }
    }
}

/// Puts pictures with see-through parts on the window, which `Canvas` cannot.
struct Paint {
    window: Rc<WindowRenderingContext>,
    made: Option<(glow::Program, glow::VertexArray, glow::Texture)>,
    has_failed: bool,
}

const CORNERS: &str = "uniform vec4 area;
out vec2 at;
void main() {
    at = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    gl_Position = vec4(area.xy + at * area.zw, 0.0, 1.0);
}";
const PIXELS: &str = "uniform sampler2D picture;
in vec2 at;
out vec4 color;
void main() {
    color = texture(picture, at);
}";

impl Paint {
    fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self { window, made: None, has_failed: false }
    }

    fn draw(&mut self, picture: &Picture, (left, top): (f64, f64)) {
        if self.has_failed {
            return;
        }
        let gl = self.window.glow_gl_api();
        self.window.prepare_for_rendering();
        // SAFETY: the window's context is current while it is drawn, the names come from it, and the
        // pixels are as many as the size says.
        unsafe {
            let known = Known::read(&gl);
            if self.made.is_none() {
                self.made = make(&gl);
            }
            let Some((program, corners, texture)) = self.made else {
                self.has_failed = true;
                known.restore(&gl);
                return;
            };
            let size = self.window.size();
            let (width, height) = (f64::from(size.width.max(1)), f64::from(size.height.max(1)));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            let side = picture.side as i32;
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                side,
                side,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&picture.pixels)),
            );
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(corners));
            let area = gl.get_uniform_location(program, "area");
            let side = picture.side as f64;
            gl.uniform_4_f32(
                area.as_ref(),
                (left / width * 2.0 - 1.0) as f32,
                (1.0 - top / height * 2.0) as f32,
                (side / width * 2.0) as f32,
                (-side / height * 2.0) as f32,
            );
            gl.viewport(0, 0, size.width as i32, size.height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            known.restore(&gl);
        }
    }
}

impl Drop for Paint {
    fn drop(&mut self) {
        if let Some((program, corners, texture)) = self.made.take()
            && self.window.make_current().is_ok()
        {
            let gl = self.window.glow_gl_api();
            // SAFETY: as in `draw`.
            unsafe {
                gl.delete_program(program);
                gl.delete_vertex_array(corners);
                gl.delete_texture(texture);
            }
        }
    }
}

/// What the engine may count on when it draws the next time.
struct Known {
    program: Option<glow::Program>,
    corners: Option<glow::VertexArray>,
    unit: u32,
    texture: Option<glow::Texture>,
    viewport: [i32; 4],
    blend: [i32; 4],
    switches: [(u32, bool); 4],
}

impl Known {
    /// # Safety
    ///
    /// The context must be current.
    unsafe fn read(gl: &glow::Context) -> Self {
        unsafe {
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let unit = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            gl.active_texture(glow::TEXTURE0);
            Self {
                program: gl.get_parameter_program(glow::CURRENT_PROGRAM),
                corners: gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING),
                unit,
                texture: gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
                viewport,
                blend: [
                    glow::BLEND_SRC_RGB,
                    glow::BLEND_DST_RGB,
                    glow::BLEND_SRC_ALPHA,
                    glow::BLEND_DST_ALPHA,
                ]
                .map(|name| gl.get_parameter_i32(name)),
                switches: [glow::SCISSOR_TEST, glow::DEPTH_TEST, glow::CULL_FACE, glow::BLEND]
                    .map(|name| (name, gl.is_enabled(name))),
            }
        }
    }

    /// # Safety
    ///
    /// The context must be current.
    unsafe fn restore(self, gl: &glow::Context) {
        unsafe {
            gl.use_program(self.program);
            gl.bind_vertex_array(self.corners);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, self.texture);
            gl.active_texture(self.unit);
            let [left, bottom, width, height] = self.viewport;
            gl.viewport(left, bottom, width, height);
            let [src, dst, src_alpha, dst_alpha] = self.blend.map(|value| value as u32);
            gl.blend_func_separate(src, dst, src_alpha, dst_alpha);
            for (name, is_on) in self.switches {
                match is_on {
                    true => gl.enable(name),
                    false => gl.disable(name),
                }
            }
        }
    }
}

/// # Safety
///
/// The context must be current.
unsafe fn make(
    gl: &glow::Context,
) -> Option<(glow::Program, glow::VertexArray, glow::Texture)> {
    let version = match gl.version().is_embedded {
        true => "#version 300 es\nprecision highp float;\n",
        false => "#version 150\n",
    };
    unsafe {
        let program = gl.create_program().ok()?;
        let mut shaders = Vec::new();
        for (kind, source) in [(glow::VERTEX_SHADER, CORNERS), (glow::FRAGMENT_SHADER, PIXELS)] {
            let shader = gl.create_shader(kind).ok()?;
            gl.shader_source(shader, &format!("{version}{source}"));
            gl.compile_shader(shader);
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        for shader in shaders {
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            eprintln!("sanderling: no companion: {}", gl.get_program_info_log(program));
            gl.delete_program(program);
            return None;
        }
        let corners = gl.create_vertex_array().ok()?;
        let texture = gl.create_texture().ok()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        Some((program, corners, texture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: f64 = 600.0;

    fn world(now: Instant) -> World {
        World {
            now,
            is_loading: false,
            is_seen: true,
            reduces_motion: false,
            is_weak: false,
            last_input: None,
            mouse: None,
            room: ROOM,
        }
    }

    /// Goes on as the browser does, until it stands or the time is over. Returns the last moment.
    fn live(mind: &mut Mind, mut world: World, lasting: Duration) -> Instant {
        let end = world.now + lasting;
        while let Some(next) = mind.step(&world)
            && next < end
        {
            world.now = next;
        }
        world.now
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn it_stands_without_pictures() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        // Only for its next scene.
        assert_eq!(mind.step(&world(start)), Some(start + PLAYS_EVERY));
        assert!(mind.is_still());
        assert_eq!(mind.clock, 0.0);
    }

    #[test]
    fn it_plays_its_scene_once_and_stands_again() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        mind.step(&world(start));
        let begun = start + PLAYS_EVERY;
        assert!(mind.step(&world(begun)).is_some_and(|next| next <= begun + FRAME));
        assert!(!mind.is_still());
        let now = live(&mut mind, world(begun), SECOND * 12);
        let lasted = (now - begun).as_secs_f32();
        assert!(mind.is_still() && (SCENE - 0.1..SCENE + 0.2).contains(&lasted), "{lasted}");
        // Without a graphics card it would cost too much.
        let mut mind = Mind::new(start);
        mind.step(&World { is_weak: true, ..world(begun) });
        assert!(mind.is_still());
    }

    /// Or its feet would slide.
    #[test]
    fn it_runs_as_fast_as_its_feet() {
        let figure = Sculpture::new(Scene::parse(&text()).unwrap(), 24);
        let far = 3.9 * 2.0 * 13f32.to_radians().tan();
        let speed = f64::from(figure.speed() / far) * SIZE;
        assert!((speed - SPEED).abs() < 10.0, "{speed}");
    }

    #[test]
    fn it_runs_while_a_page_loads_and_then_home() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        let loading = World { is_loading: true, ..world(start) };
        assert_eq!(mind.step(&loading), Some(start + RUNS_AFTER));
        let now = live(&mut mind, loading, SECOND * 4);
        assert_eq!(mind.doing, Doing::Running);
        assert!(mind.away > 10.0, "{}", mind.away);
        let now = live(&mut mind, world(now), SECOND * 19);
        assert!(mind.is_still());
        assert_eq!(mind.away, 0.0);
        assert!(now < start + SECOND * 18);
    }

    #[test]
    fn it_stays_within_its_room_and_turns_around() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        let mut loading = World { is_loading: true, ..world(start) };
        let (mut farthest, mut came_back) = (0.0f64, false);
        while let Some(next) = mind.step(&loading)
            && next < start + SECOND * 8
        {
            assert!((0.0..=ROOM).contains(&mind.away));
            farthest = farthest.max(mind.away);
            came_back |= mind.away < farthest - 100.0;
            loading.now = next;
        }
        assert_eq!(farthest, ROOM);
        assert!(came_back);
        // The window got smaller.
        loading.room = 50.0;
        mind.step(&loading);
        assert!(mind.away <= 50.0);
    }

    #[test]
    fn short_loads_and_endless_ones() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        mind.step(&World { is_loading: true, ..world(start) });
        mind.step(&world(start + RUNS_AFTER / 2));
        assert!(mind.is_still());
        let now = live(&mut mind, World { is_loading: true, ..world(start + SECOND) }, SECOND * 60);
        assert!(mind.is_still() && now < start + RUNS_FOR + SECOND * 16);
    }

    #[test]
    fn without_a_graphics_card_it_leaves_the_processor_to_the_page() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        let loading = World { is_loading: true, is_weak: true, ..world(start) };
        live(&mut mind, loading, SECOND * 4);
        mind.step(&World { now: start + SECOND, ..loading });
        assert!(mind.is_still());
        assert!(is_processor("llvmpipe (LLVM 20.1.2, 256 bits)"));
        assert!(is_processor("ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11)"));
        assert!(!is_processor("NVIDIA GeForce RTX 4070/PCIe/SSE2"));
        assert!(!is_processor("Apple M3"));
    }

    #[test]
    fn nobody_sees_it_run_for_a_page_that_loads_by_itself() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        mind.step(&world(start));
        let later = start + WATCHED_FOR * 2;
        mind.step(&World { is_loading: true, ..world(later) });
        let later = later + SECOND;
        mind.step(&World { is_loading: true, ..world(later) });
        assert_eq!(mind.doing, Doing::Standing);
    }

    #[test]
    fn it_naps_without_pictures_and_wakes_up() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        mind.step(&world(start));
        let now = live(&mut mind, world(start + NAPS_AFTER), SECOND * 9);
        assert_eq!(mind.doing, Doing::Napping);
        assert_eq!(mind.step(&world(now + SECOND)), None);
        let awake = World { last_input: Some(now + SECOND * 2), ..world(now + SECOND * 2) };
        assert!(mind.step(&awake).is_some());
        assert_eq!(mind.doing, Doing::Standing);
    }

    #[test]
    fn it_looks_at_the_mouse_only_now_and_then() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        let moved = |now, x| World { mouse: Some((x, 0.5)), ..world(now) };
        mind.step(&moved(start, -0.5));
        assert_eq!(mind.doing, Doing::Glancing);
        let now = live(&mut mind, moved(start, -0.5), SECOND * 11);
        assert!(mind.is_still() && now < start + SECOND * 10);
        mind.step(&moved(start + GLANCES_EVERY - SECOND / 10, -0.6));
        assert!(mind.is_still());
        mind.step(&moved(now + GLANCES_EVERY + SECOND, -0.7));
        assert_eq!(mind.doing, Doing::Glancing);
    }

    #[test]
    fn a_click_and_a_nudge_end_by_themselves() {
        let start = Instant::now();
        let mut mind = Mind::new(start);
        mind.cheer(start);
        let now = live(&mut mind, world(start), SECOND * 11);
        assert!(mind.is_still() && now > start + CHEERS_FOR && now < start + SECOND * 10);
        mind.nudge(now);
        live(&mut mind, world(now), SECOND * 3);
        assert_eq!(mind.away, ROOM / 2.0);
        // Again while it is there changes nothing.
        mind.nudge(now + SECOND * 3);
        assert_eq!(mind.since, now);
        live(&mut mind, world(now + SECOND * 3), SECOND * 19);
        assert!(mind.is_still());
    }

    #[test]
    fn nothing_moves_where_nobody_looks_or_wants_it() {
        let start = Instant::now();
        for change in [
            |world: &mut World| world.is_seen = false,
            |world: &mut World| world.reduces_motion = true,
        ] {
            let mut mind = Mind::new(start);
            let loading = World { is_loading: true, ..world(start) };
            let now = live(&mut mind, loading, SECOND * 2);
            assert!(mind.away > 0.0);
            let mut quiet = World { now, ..loading };
            change(&mut quiet);
            assert_eq!(mind.step(&quiet), None);
            assert!(mind.is_still());
            mind.cheer(now);
            assert_eq!(mind.step(&quiet), None);
            assert!(mind.is_still());
        }
    }

    #[test]
    fn the_figure_can_be_drawn_with_a_shadow_and_open_eyes() {
        let figure = Sculpture::new(Scene::parse(&text()).unwrap(), 24);
        let side = 60;
        let draw = |pose: &Pose| {
            let mut pixels = vec![0; side * side * 4];
            figure.draw(&mut Easel::default(), &mut pixels, side, side, pose);
            pixels
        };
        let mut pixels = draw(&Mind::new(Instant::now()).pose());
        // Around it is nothing, neither at the top nor at the bottom.
        let alpha = |pixels: &[u8], x: usize, y: usize| pixels[(y * side + x) * 4 + 3];
        assert_eq!((alpha(&pixels, 2, 2), alpha(&pixels, 30, 58)), (0, 0));
        assert_eq!(alpha(&pixels, 30, 30), 255);
        let before = alpha(&pixels, 20, 50);
        add_shadow(&mut pixels, side);
        assert!(alpha(&pixels, 20, 50) > before);
        assert_eq!(alpha(&pixels, 30, 30), 255);
    }
}
