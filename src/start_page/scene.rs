//! Draws the scene behind the start page on the graphics card, see `scene.frag`.
//!
//! How much detail it has depends on how long the first pictures take. On a computer without a fast
//! graphics card the scene stands still, and is drawn only once.

use std::rc::Rc;
use std::time::{Duration, Instant};

use glow::HasContext;
use servo::{RenderingContext, WindowRenderingContext};

use super::film::Film;
use crate::mood::look::{Look, NUMBERS};

/// A triangle that covers everything.
const CORNERS: &str = "
void main() {
    gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0);
}";
/// A picture over what is there already. `place` and `part` are left, top, width and height.
const LAY_CORNERS: &str = "
uniform vec4 place;
uniform vec4 part;
uniform vec2 window;
out vec2 at;
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    at = part.xy + corner * part.zw;
    vec2 spot = (place.xy + corner * place.zw) / window * 2.0 - 1.0;
    gl_Position = vec4(spot.x, -spot.y, 0.0, 1.0);
}";
const LAY: &str = "
uniform sampler2D picture;
uniform vec4 tint;
in vec2 at;
out vec4 color;
void main() {
    color = texture(picture, at) * tint;
}";
const SHORE: &str = include_str!("scene.frag");

/// The most pixels that are worked out, by level. On larger windows the shore is enlarged.
const PIXELS: [f64; 3] = [500_000.0, 1_300_000.0, 2_400_000.0];
/// How long a picture may take for the shore to move, and to get or keep the full detail.
const FAST: Duration = Duration::from_millis(5);
const SLOW: Duration = Duration::from_millis(11);
/// The first picture also has to get the card going, so the ones after it count.
const TRIALS: u32 = 3;
/// How long the one picture may take on the processor, where the window stands still meanwhile.
const LONGEST: Duration = Duration::from_secs(3);
/// So many columns of it tell how long that will be.
const STRIP: i32 = 4;
/// Seconds until a traced picture is all there.
const FILM_COMES: f32 = 1.2;

pub struct Scene {
    window: Rc<WindowRenderingContext>,
    /// None if the card does not take them. The page then has a plain colour.
    programs: Option<Programs>,
    /// The shore itself, and how large it is.
    picture: Option<Picture>,
    /// The one before, which fades away over the new one.
    before: Option<Picture>,
    /// The mountains, and what they were drawn for.
    land: Option<(Picture, [f32; NUMBERS])>,
    size: (i32, i32),
    film: Option<Shown>,
    /// Behind the words, and the rows that it has.
    shade: Option<(Picture, Vec<u8>)>,
    /// From 0 to 2.
    level: usize,
    trials: u32,
    best: Duration,
}

pub(super) type Picture = (glow::Framebuffer, glow::Texture);

/// A traced picture on the card.
struct Shown {
    picture: Picture,
    size: (f32, f32),
    seed: u32,
    samples: u32,
    since: Instant,
}

/// How high the land reaches, of the whole height. See `HORIZON` in the shader.
const LAND_HEIGHT: f64 = 0.6;

struct Programs {
    /// Draws the mountains, which the other one then uses.
    land: glow::Program,
    shore: glow::Program,
    lay: glow::Program,
    vertices: glow::VertexArray,
}

/// What a picture of the page is laid over the shore with.
#[derive(Clone, Copy)]
pub struct Lay {
    pub texture: glow::Texture,
    /// On the window: left, top, width and height, in pixels.
    pub place: [f32; 4],
    /// The part of the texture, from 0 to 1. A negative width is a mirror image.
    pub part: [f32; 4],
    pub tint: [f32; 4],
}

impl Scene {
    /// The window's context has to be current.
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        // With Mesa on the processor, the window stands still for every picture.
        let gl = window.glow_gl_api();
        // SAFETY: the context is current.
        let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
        let is_processor = ["llvmpipe", "softpipe", "swiftshader", "basic render", "software"]
            .iter()
            .any(|name| renderer.contains(name));
        let level = if is_processor { 0 } else { 1 };
        // macOS draws on one thread then, and even a narrow strip takes more than a minute.
        let programs = match cfg!(target_os = "macos") && is_processor {
            true => Err("it needs a graphics card".to_owned()),
            false => Programs::new(&gl, level),
        };
        let programs = programs
            .inspect_err(|error| eprintln!("sanderling: the shore of the start page: {error}"))
            .ok();
        Self {
            window,
            programs,
            picture: None,
            before: None,
            land: None,
            size: (0, 0),
            film: None,
            shade: None,
            level,
            trials: 0,
            best: Duration::MAX,
        }
    }

    /// Whether the shore can move on this computer.
    pub fn is_lively(&self) -> bool {
        self.level > 0 && self.programs.is_some()
    }

    /// Whether anything can be laid over each other at all.
    pub fn works(&self) -> bool {
        self.programs.is_some()
    }

    /// Works out a new picture of the shore for a place of this size. `seconds` are those since
    /// the shore began to move, and `tide` is an angle.
    pub fn work_out(&mut self, (width, height): (f64, f64), weather: &Look, seconds: f32, tide: f32) {
        if width < 1.0 || height < 1.0 || self.programs.is_none() {
            return;
        }
        if self.level == 0 && self.trials == 0 && self.is_too_slow((width, height), weather, seconds, tide) {
            let gl = self.window.glow_gl_api();
            if let Some(programs) = self.programs.take() {
                programs.delete(&gl);
            }
            eprintln!("sanderling: the shore of the start page would take too long without a graphics card");
            return;
        }
        self.try_out(width, height, weather, seconds, tide);
        self.render(width, height, weather, seconds, tide, None);
    }

    /// Draws a narrow strip on the processor, to tell how long the whole picture would take.
    fn is_too_slow(&mut self, (width, height): (f64, f64), weather: &Look, seconds: f32, tide: f32) -> bool {
        let gl = self.window.glow_gl_api();
        let mut strip = Duration::ZERO;
        // The first time, the programs are made ready too.
        for _ in 0..2 {
            let started = Instant::now();
            self.render(width, height, weather, seconds, tide, Some(STRIP));
            // SAFETY: the context is current. This waits until the strip is there.
            unsafe { gl.finish() };
            strip = started.elapsed();
            // SAFETY: as above, and nothing else has it. Only a part of the mountains is there.
            unsafe { forget(&gl, self.land.take().map(|(land, _)| land)) };
        }
        self.trials = TRIALS;
        strip.mul_f64(f64::from(self.size.0.max(STRIP)) / f64::from(STRIP)) > LONGEST
    }

    /// Finds out how fast the card is, with the first pictures.
    fn try_out(&mut self, width: f64, height: f64, weather: &Look, seconds: f32, tide: f32) {
        if self.level == 0 || self.trials >= TRIALS {
            return;
        }
        let gl = self.window.glow_gl_api();
        // SAFETY: the context is current. This waits until the card has nothing else to do.
        unsafe { gl.finish() };
        let started = Instant::now();
        self.render(width, height, weather, seconds, tide, None);
        // SAFETY: as above.
        unsafe { gl.finish() };
        self.trials += 1;
        if self.trials > 1 {
            self.best = self.best.min(started.elapsed());
        }
        if self.trials < TRIALS {
            return;
        }
        let level = match self.best {
            time if time <= FAST => 2,
            time if time <= SLOW => 1,
            _ => 0,
        };
        self.choose(&gl, level);
    }

    fn choose(&mut self, gl: &glow::Context, level: usize) {
        if level == self.level {
            return;
        }
        // The one that is there goes on if the other does not work.
        if let Ok(programs) = Programs::new(gl, level) {
            if let Some(old) = self.programs.replace(programs) {
                old.delete(gl);
            }
            self.level = level;
        }
    }

    /// `columns` are those in the middle if not all are wanted.
    fn render(&mut self, width: f64, height: f64, weather: &Look, seconds: f32, tide: f32, columns: Option<i32>) {
        let Some(programs) = &self.programs else { return };
        let gl = self.window.glow_gl_api();
        let smaller = (PIXELS[self.level] / (width * height)).sqrt().min(1.0);
        let size = ((width * smaller).ceil() as i32, (height * smaller).ceil() as i32);
        // SAFETY: the context is current, and every name comes from it.
        unsafe {
            if self.size != size || self.picture.is_none() {
                for old in [self.picture.take(), self.before.take(), self.land.take().map(|(land, _)| land)] {
                    forget(&gl, old);
                }
                self.picture = new_picture(&gl, size, None);
                self.size = size;
            }
            match columns {
                Some(columns) => {
                    gl.enable(glow::SCISSOR_TEST);
                    gl.scissor(size.0 / 2, 0, columns, size.1);
                }
                None => gl.disable(glow::SCISSOR_TEST),
            }
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.bind_vertex_array(Some(programs.vertices));
            // The mountains do not move, so they are drawn once.
            let still = weather.numbers(0.0);
            if self.land.as_ref().is_none_or(|(_, drawn)| *drawn != still) {
                let height = (f64::from(size.1) * LAND_HEIGHT).ceil() as i32;
                let land = match self.land.take() {
                    Some((land, _)) => Some(land),
                    None => new_picture(&gl, (size.0, height), None),
                };
                let Some(land) = land else { return };
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(land.0));
                gl.viewport(0, 0, size.0, height);
                gl.use_program(Some(programs.land));
                let place = |name| gl.get_uniform_location(programs.land, name);
                gl.uniform_2_f32(place("size").as_ref(), size.0 as f32, size.1 as f32);
                gl.uniform_1_f32(place("time").as_ref(), 0.0);
                gl.uniform_4_f32_slice(place("look").as_ref(), &still);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                self.land = Some((land, still));
            }
            let (Some((framebuffer, _)), Some(((_, land), _))) = (self.picture, &self.land) else { return };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.viewport(0, 0, size.0, size.1);
            gl.use_program(Some(programs.shore));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(*land));
            let place = |name| gl.get_uniform_location(programs.shore, name);
            gl.uniform_2_f32(place("size").as_ref(), size.0 as f32, size.1 as f32);
            gl.uniform_1_f32(place("time").as_ref(), seconds);
            gl.uniform_1_i32(place("land").as_ref(), 0);
            gl.uniform_4_f32_slice(place("look").as_ref(), &weather.numbers(tide));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
        self.window.prepare_for_rendering();
    }

    /// The traced picture that is there: its seed and how good it is.
    pub fn film(&self) -> Option<(u32, u32)> {
        self.film.as_ref().map(|film| (film.seed, film.samples))
    }

    /// How much of the traced picture of this scene has come in. None if there is none.
    pub fn film_arrived(&self, seed: u32, now: Instant) -> Option<f32> {
        let film = self.film.as_ref().filter(|film| film.seed == seed)?;
        Some((now.duration_since(film.since).as_secs_f32() / FILM_COMES).min(1.0))
    }

    pub fn take_film(&mut self, film: &Film, now: Instant) {
        let gl = self.window.glow_gl_api();
        let size = (film.width as i32, film.height as i32);
        // SAFETY: the context is current, and there are four bytes for each pixel.
        unsafe {
            let Some(picture) = new_picture(&gl, size, Some(&film.pixels)) else { return };
            // A better one of the same scene takes its place at once.
            let since = match self.film.take() {
                Some(old) => {
                    forget(&gl, Some(old.picture));
                    if old.seed == film.seed { old.since } else { now }
                }
                None => now,
            };
            let Film { seed, samples, .. } = *film;
            self.film = Some(Shown { picture, size: (size.0 as f32, size.1 as f32), seed, samples, since });
        }
        self.window.prepare_for_rendering();
    }

    /// Lays it over the scene. Returns how much of it is there.
    pub fn show_film(&self, seed: u32, place: [f32; 4], now: Instant) -> f32 {
        let (Some(part), Some(film)) = (self.film_arrived(seed, now), &self.film) else { return 0.0 };
        let tint = part * part * (3.0 - 2.0 * part);
        // Its first row is the top one.
        self.lay(&[Lay { texture: film.picture.1, place, part: fitting(film.size, place), tint: [tint; 4] }]);
        tint
    }

    /// Some pixels of the lowest `part` of what is there: of the traced picture, or of the other one.
    pub fn lowest(&self, of_film: bool, part: f32) -> Option<Vec<u8>> {
        const SIZE: (i32, i32) = (96, 48);
        let (from, (width, height), is_film) = match &self.film {
            Some(film) if of_film => (film.picture.0, (film.size.0 as i32, film.size.1 as i32), true),
            _ if of_film => return None,
            _ => (self.picture?.0, self.size, false),
        };
        let rows = ((height as f32 * part) as i32).clamp(1, height);
        // The first row of the traced one is the top, and that of the other one is the bottom.
        let first = if is_film { height - rows } else { 0 };
        let gl = self.window.glow_gl_api();
        let mut pixels = vec![0; (SIZE.0 * SIZE.1 * 4) as usize];
        // SAFETY: the context is current, and there are four bytes for each pixel.
        unsafe {
            let small = new_picture(&gl, SIZE, None)?;
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(from));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(small.0));
            gl.blit_framebuffer(0, first, width, first + rows, 0, 0, SIZE.0, SIZE.1, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(small.0));
            let into = glow::PixelPackData::Slice(Some(&mut pixels));
            gl.read_pixels(0, 0, SIZE.0, SIZE.1, glow::RGBA, glow::UNSIGNED_BYTE, into);
            forget(&gl, Some(small));
        }
        self.window.prepare_for_rendering();
        Some(pixels)
    }

    /// Lays a shade over the window that is the same from left to right. `rows` go down.
    pub fn shade(&mut self, rows: &[u8], place: [f32; 4]) {
        if self.shade.as_ref().is_none_or(|(_, drawn)| drawn != rows) {
            let gl = self.window.glow_gl_api();
            // SAFETY: the context is current, and there are four bytes for each row.
            unsafe {
                forget(&gl, self.shade.take().map(|(shade, _)| shade));
                let picture = new_picture(&gl, (1, rows.len() as i32 / 4), Some(rows));
                self.shade = picture.map(|picture| (picture, rows.to_owned()));
            }
            self.window.prepare_for_rendering();
        }
        if let Some(((_, texture), _)) = self.shade {
            self.lay(&[Lay { texture, place, part: [0.0, 0.0, 1.0, 1.0], tint: [1.0; 4] }]);
        }
    }

    /// Keeps the picture of the scene so far, for the next one to come out of it.
    pub fn change(&mut self) {
        let gl = self.window.glow_gl_api();
        // SAFETY: the context is current.
        unsafe { forget(&gl, self.before.take()) };
        self.before = self.picture.take();
    }

    /// Puts the last picture on the window. `part` is how much of it has come out of the one before.
    pub fn show(&self, place: [f32; 4], part: f32) {
        // OpenGL has the first row at the bottom.
        let lay = |picture: Option<Picture>, tint| {
            picture.map(|(_, texture)| Lay { texture, place, part: [0.0, 1.0, 1.0, -1.0], tint: [tint; 4] })
        };
        let before = lay(self.before.filter(|_| part < 1.0), 1.0 - part);
        let pictures: Vec<Lay> = [lay(self.picture, 1.0), before].into_iter().flatten().collect();
        self.lay(&pictures);
    }

    /// Lays pictures over what is on the window, one after the other. Their colours are multiplied
    /// with their opacity already.
    pub fn lay(&self, pictures: &[Lay]) {
        let Some(programs) = &self.programs else { return };
        let gl = self.window.glow_gl_api();
        let window = self.window.size();
        self.window.prepare_for_rendering();
        // SAFETY: as in `render`.
        unsafe {
            gl.viewport(0, 0, window.width as i32, window.height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(programs.lay));
            gl.bind_vertex_array(Some(programs.vertices));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            let place = |name| gl.get_uniform_location(programs.lay, name);
            gl.uniform_1_i32(place("picture").as_ref(), 0);
            gl.uniform_2_f32(place("window").as_ref(), window.width as f32, window.height as f32);
            for picture in pictures {
                gl.bind_texture(glow::TEXTURE_2D, Some(picture.texture));
                gl.uniform_4_f32_slice(place("place").as_ref(), &picture.place);
                gl.uniform_4_f32_slice(place("part").as_ref(), &picture.part);
                gl.uniform_4_f32_slice(place("tint").as_ref(), &picture.tint);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::BLEND);
        }
    }

}

/// The part of a picture that fills a place without changing its shape.
fn fitting((width, height): (f32, f32), [_, _, wide, high]: [f32; 4]) -> [f32; 4] {
    let larger = (wide / width).max(high / height);
    let (across, down) = (wide / (width * larger), high / (height * larger));
    [(1.0 - across) / 2.0, (1.0 - down) / 2.0, across, down]
}

/// # Safety
///
/// The context must be current.
pub(super) unsafe fn forget(gl: &glow::Context, picture: Option<Picture>) {
    if let Some((framebuffer, texture)) = picture {
        unsafe {
            gl.delete_framebuffer(framebuffer);
            gl.delete_texture(texture);
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if self.window.make_current().is_err() {
            return;
        }
        let gl = self.window.glow_gl_api();
        // SAFETY: the context is current.
        unsafe {
            forget(&gl, self.picture.take());
            forget(&gl, self.before.take());
            forget(&gl, self.film.take().map(|film| film.picture));
            forget(&gl, self.land.take().map(|(land, _)| land));
            forget(&gl, self.shade.take().map(|(shade, _)| shade));
        }
        if let Some(programs) = self.programs.take() {
            programs.delete(&gl);
        }
    }
}

impl Programs {
    fn new(gl: &glow::Context, level: usize) -> Result<Self, String> {
        let version = match gl.version().is_embedded {
            true => "#version 300 es\nprecision highp float;\nprecision highp int;\n",
            false => "#version 150\n",
        };
        let land = format!("{version}#define LAND\n#define DETAIL {level}\n{SHORE}");
        let shore = format!("{version}#define DETAIL {level}\n{SHORE}");
        // SAFETY: the context is current.
        unsafe {
            // If one of them fails, the others stay until the window closes, and nobody tries again.
            let corners = format!("{version}{CORNERS}");
            Ok(Self {
                land: link(gl, &corners, &land)?,
                shore: link(gl, &corners, &shore)?,
                lay: link(gl, &format!("{version}{LAY_CORNERS}"), &format!("{version}{LAY}"))?,
                vertices: gl.create_vertex_array()?,
            })
        }
    }

    fn delete(self, gl: &glow::Context) {
        // SAFETY: the context is current.
        unsafe {
            gl.delete_program(self.land);
            gl.delete_program(self.shore);
            gl.delete_program(self.lay);
            gl.delete_vertex_array(self.vertices);
        }
    }
}

/// # Safety
///
/// The context must be current.
pub(super) unsafe fn link(gl: &glow::Context, corners: &str, pixels: &str) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [(glow::VERTEX_SHADER, corners), (glow::FRAGMENT_SHADER, pixels)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let error = gl.get_shader_info_log(shader);
                gl.delete_shader(shader);
                gl.delete_program(program);
                return Err(error);
            }
            gl.attach_shader(program, shader);
            // Goes away with the program.
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let error = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(error);
        }
        Ok(program)
    }
}

/// # Safety
///
/// The context must be current.
pub(super) unsafe fn new_picture(gl: &glow::Context, (width, height): (i32, i32), pixels: Option<&[u8]>) -> Option<(glow::Framebuffer, glow::Texture)> {
    unsafe {
        let texture = gl.create_texture().ok()?;
        let framebuffer = gl.create_framebuffer().ok()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(pixels),
        );
        for (parameter, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        Some((framebuffer, texture))
    }
}
