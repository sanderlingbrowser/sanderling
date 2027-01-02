//! A small burst of paper for when everything is done: curled pieces and ribbons that tumble in
//! space, each lit from where it turns to.
//!
//! Where a piece is follows from the time alone, so a slow computer shows fewer pictures of the same
//! burst. Everything is worked out here, and the graphics card only fills the triangles.

use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Instant;

use glow::HasContext;
use servo::{RenderingContext, WindowRenderingContext};

use super::scene::{Picture, forget, link, new_picture};

/// Seconds until the last one is gone.
pub const LASTS: f32 = 3.6;
const FADES: f32 = 0.7;
const PIECES: usize = 190;
const RIBBONS: usize = 9;
/// How far away the eyes are, in points of the page.
const EYES: f32 = 900.0;
/// How fast the air slows them down, and how fast they sink then.
const DRAG: f32 = 2.1;
const SINKS: f32 = 190.0;
/// The most pixels that the burst is drawn with, and the same for a slow card. It is enlarged on larger
/// windows.
const PIXELS: f64 = 2_200_000.0;
const FEWER_PIXELS: f64 = 500_000.0;
const SAMPLES: i32 = 4;
/// Two for the place and four for the colour.
const NUMBERS: usize = 6;

const COLORS: [[f32; 3]; 7] =
    [[0.91, 0.33, 0.20], [1.0, 0.95, 0.85], [0.98, 0.73, 0.25], [0.16, 0.62, 0.60], [0.25, 0.47, 0.86], [0.93, 0.50, 0.62], [0.55, 0.40, 0.80]];

type V3 = [f32; 3];

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: V3) -> V3 {
    let long = dot(a, a).sqrt().max(1e-6);
    a.map(|part| part / long)
}

/// Turned around an axis that is 1 long.
fn turned(a: V3, axis: V3, angle: f32) -> V3 {
    let (sin, cos) = angle.sin_cos();
    let (side, along) = (cross(axis, a), dot(axis, a) * (1.0 - cos));
    std::array::from_fn(|i| a[i] * cos + side[i] * sin + axis[i] * along)
}

struct Piece {
    speed: V3,
    axis: V3,
    start: f32,
    spin: f32,
    /// Half of its width and length.
    size: [f32; 2],
    /// How much it is bent, all along, and how much of a screw it is.
    curl: f32,
    screw: f32,
    parts: usize,
    sways: f32,
    color: [f32; 3],
}

pub struct Burst {
    /// On the window, in pixels.
    from: [f32; 2],
    pub started: Instant,
    pieces: Vec<Piece>,
}

impl Burst {
    /// `reach` is how much room there is above it, in points of the page.
    pub fn new(from: [f32; 2], reach: f32, mut seed: u64) -> Self {
        let reach = reach.clamp(150.0, 900.0);
        // SplitMix64.
        let mut dice = |least: f32, most: f32| {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = (seed ^ (seed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            least + (most - least) * ((mixed ^ (mixed >> 31)) >> 40) as f32 / (1 << 24) as f32
        };
        let pieces = (0..PIECES + RIBBONS).map(|index| {
            let is_ribbon = index >= PIECES;
            // Up, and more to the right, where there is room.
            let (side, away) = (dice(-0.7, 1.35), dice(-1.0, 1.0));
            let speed = dice(0.12, 1.0).sqrt() * reach * DRAG * 1.3;
            let way = unit([side, -1.15, away * 0.6]);
            Piece {
                speed: way.map(|part| part * speed),
                axis: unit([dice(-1.0, 1.0), dice(-1.0, 1.0), dice(-1.0, 1.0)]),
                start: dice(0.0, TAU),
                spin: dice(4.0, 11.0) * if is_ribbon { 0.35 } else { 1.0 } * if dice(0.0, 1.0) < 0.5 { -1.0 } else { 1.0 },
                size: if is_ribbon { [2.6, dice(26.0, 42.0)] } else { [dice(3.2, 5.0), dice(5.0, 8.5)] },
                curl: if is_ribbon { dice(9.0, 14.0) } else { dice(-1.5, 1.5) },
                screw: if is_ribbon { 1.0 } else { 0.0 },
                parts: if is_ribbon { 26 } else { 4 },
                sways: dice(0.0, TAU),
                color: COLORS[(dice(0.0, COLORS.len() as f32) as usize).min(COLORS.len() - 1)],
            }
        });
        Self { from, started: Instant::now(), pieces: pieces.collect() }
    }

    pub fn is_over(&self, now: Instant) -> bool {
        now.duration_since(self.started).as_secs_f32() >= LASTS
    }

    /// The triangles after so many seconds, those far away first, for a place on the window of this
    /// size.
    fn triangles(&self, time: f32, [left, top, width, height]: [f32; 4], scale: f32) -> Vec<f32> {
        let fades = ((LASTS - time) / FADES).clamp(0.0, 1.0);
        let slowed = (1.0 - (-DRAG * time).exp()) / DRAG;
        let light = unit([-0.45, -0.75, 0.6]);
        let gleam = unit([light[0], light[1], light[2] + 1.0]);
        let mut shapes: Vec<(f32, Vec<f32>)> = Vec::with_capacity(self.pieces.len());
        for piece in &self.pieces {
            let sway = (piece.sways + time * 3.1).sin() * 16.0 * (time * 1.4).min(1.0);
            let middle = [
                piece.speed[0] * slowed + sway,
                piece.speed[1] * slowed + SINKS * (time - slowed),
                piece.speed[2] * slowed,
            ];
            let angle = piece.start + piece.spin * time;
            let [half_wide, half_long] = piece.size;
            // Across, and along a bow of the same length.
            let point = |part: f32, side: f32| -> (V3, V3) {
                let bent = piece.curl * (part - 0.5);
                let round = if piece.curl.abs() > 0.05 { 2.0 * half_long / piece.curl } else { 1e3 };
                let flat = if piece.curl.abs() > 0.05 { round * bent.sin() } else { 2.0 * half_long * (part - 0.5) };
                let high = if piece.curl.abs() > 0.05 { round * (1.0 - bent.cos()) } else { 0.0 };
                let along = piece.screw * (part - 0.5) * 2.0 * half_long;
                let at = [side * half_wide + along, flat, high];
                let normal = [0.0, -bent.sin(), bent.cos()];
                (turned(at, piece.axis, angle), turned(normal, piece.axis, angle))
            };
            let corner = |part: f32, side: f32| -> Option<[f32; NUMBERS]> {
                let (at, normal) = point(part, side);
                let away = EYES - middle[2] - at[2];
                // Right in front of the eyes, or behind them.
                if away < 120.0 {
                    return None;
                }
                let near = EYES / away * scale;
                let x = self.from[0] + (middle[0] + at[0]) * near - left;
                let y = self.from[1] + (middle[1] + at[1]) * near - top;
                let lit = dot(normal, light);
                // Light also comes through paper.
                let light = 0.42 + 0.62 * if lit > 0.0 { lit } else { -lit * 0.55 };
                let shine = dot(normal, gleam).abs().powi(28) * 0.45;
                let color = piece.color.map(|part| ((part * light + shine).min(1.0)) * fades);
                Some([x / width * 2.0 - 1.0, 1.0 - y / height * 2.0, color[0], color[1], color[2], fades])
            };
            let rows: Option<Vec<_>> = (0..=piece.parts)
                .map(|row| {
                    let part = row as f32 / piece.parts as f32;
                    Some([corner(part, -1.0)?, corner(part, 1.0)?])
                })
                .collect();
            let Some(rows) = rows else { continue };
            let strip = rows.windows(2).flat_map(|pair| {
                let ([a, b], [c, d]) = (pair[0], pair[1]);
                [a, b, c, b, d, c].into_iter().flatten()
            });
            shapes.push((middle[2], strip.collect()));
        }
        shapes.sort_by(|a, b| a.0.total_cmp(&b.0));
        shapes.into_iter().flat_map(|(_, shape)| shape).collect()
    }
}

const CORNERS: &str = "
in vec2 at;
in vec4 tone;
out vec4 color;
void main() {
    color = tone;
    gl_Position = vec4(at.x, -at.y, 0.0, 1.0);
}";
const INSIDE: &str = "
in vec4 color;
out vec4 result;
void main() {
    result = color;
}";

/// What draws it. It goes away with the burst.
pub struct Cannon {
    window: Rc<WindowRenderingContext>,
    program: glow::Program,
    vertices: glow::VertexArray,
    buffer: glow::Buffer,
    /// With several samples for each pixel, so that the edges are smooth.
    fine: (glow::Framebuffer, glow::Renderbuffer),
    picture: Picture,
    size: (i32, i32),
    wanted: [f32; 2],
}

impl Cannon {
    /// For a place of this size. None if the card cannot. The window's context has to be current.
    pub fn new(window: Rc<WindowRenderingContext>, [width, height]: [f32; 2], is_fast: bool) -> Option<Self> {
        let gl = window.glow_gl_api();
        let most = if is_fast { PIXELS } else { FEWER_PIXELS };
        let smaller = (most / f64::from(width * height).max(1.0)).sqrt().min(1.0) as f32;
        let size = ((width * smaller) as i32, (height * smaller) as i32);
        if size.0 < 1 || size.1 < 1 {
            return None;
        }
        let version = match gl.version().is_embedded {
            true => "#version 300 es\nprecision highp float;\n",
            false => "#version 150\n",
        };
        // SAFETY: the context is current. What fails here ends the burst, and the little that was
        // made before goes away with the window.
        unsafe {
            let program = link(&gl, &format!("{version}{CORNERS}"), &format!("{version}{INSIDE}")).ok()?;
            let samples = gl.get_parameter_i32(glow::MAX_SAMPLES).clamp(0, SAMPLES);
            let picture = new_picture(&gl, size, None)?;
            let (framebuffer, renderbuffer) = (gl.create_framebuffer().ok()?, gl.create_renderbuffer().ok()?);
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(renderbuffer));
            gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, samples, glow::RGBA8, size.0, size.1);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(renderbuffer));
            let is_whole = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            let (vertices, buffer) = (gl.create_vertex_array().ok()?, gl.create_buffer().ok()?);
            gl.bind_vertex_array(Some(vertices));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            let long = (NUMBERS * 4) as i32;
            for (name, count, from) in [("at", 2, 0), ("tone", 4, 8)] {
                let place = gl.get_attrib_location(program, name)?;
                gl.enable_vertex_attrib_array(place);
                gl.vertex_attrib_pointer_f32(place, count, glow::FLOAT, false, long, from);
            }
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            drop(gl);
            window.prepare_for_rendering();
            let cannon = Self { window, program, vertices, buffer, fine: (framebuffer, renderbuffer), picture, size, wanted: [width, height] };
            is_whole.then_some(cannon)
        }
    }

    pub fn fits(&self, size: [f32; 2]) -> bool {
        self.wanted == size
    }

    /// The burst as it is now, to lay over the window. Its first row is at the top.
    pub fn draw(&self, burst: &Burst, now: Instant, place: [f32; 4], scale: f32) -> glow::Texture {
        let time = now.duration_since(burst.started).as_secs_f32();
        let triangles = burst.triangles(time, place, scale);
        let bytes: Vec<u8> = triangles.iter().flat_map(|number| number.to_ne_bytes()).collect();
        let gl = self.window.glow_gl_api();
        let (width, height) = self.size;
        // SAFETY: the context is current, and the buffer has as many corners as are drawn.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fine.0));
            gl.viewport(0, 0, width, height);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vertices));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLES, 0, (triangles.len() / NUMBERS) as i32);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::BLEND);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fine.0));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.picture.0));
            gl.blit_framebuffer(0, 0, width, height, 0, 0, width, height, glow::COLOR_BUFFER_BIT, glow::NEAREST);
        }
        self.window.prepare_for_rendering();
        self.picture.1
    }
}

impl Drop for Cannon {
    fn drop(&mut self) {
        if self.window.make_current().is_err() {
            return;
        }
        let gl = self.window.glow_gl_api();
        // SAFETY: the context is current, and nothing else has these.
        unsafe {
            forget(&gl, Some(self.picture));
            gl.delete_framebuffer(self.fine.0);
            gl.delete_renderbuffer(self.fine.1);
            gl.delete_buffer(self.buffer);
            gl.delete_vertex_array(self.vertices);
            gl.delete_program(self.program);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bursts_and_comes_down() {
        let burst = Burst::new([200.0, 600.0], 500.0, 7);
        let place = [0.0, 100.0, 1000.0, 800.0];
        for step in 0..=36 {
            let triangles = burst.triangles(step as f32 * 0.1, place, 1.0);
            assert!(triangles.len() % (3 * NUMBERS) == 0 && triangles.iter().all(|number| number.is_finite()));
            let most = (PIECES * 4 + RIBBONS * 26) * 6 * NUMBERS;
            assert!(triangles.len() <= most && triangles.len() > most / 2, "{step}");
            assert!(triangles.chunks(NUMBERS).all(|corner| corner[2..].iter().all(|tone| (0.0..=1.0).contains(tone))));
        }
        let middle = |time| {
            let triangles = burst.triangles(time, place, 1.0);
            triangles.chunks(NUMBERS).map(|corner| corner[1]).sum::<f32>() / (triangles.len() / NUMBERS) as f32
        };
        assert!(middle(0.0) < middle(0.5) && middle(0.9) > middle(3.0), "up, and then down");
        assert!(burst.triangles(LASTS, place, 1.0).iter().skip(5).step_by(NUMBERS).all(|there| *there == 0.0));
    }
}
