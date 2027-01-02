//! Waves that run up the sand, and open sea behind them.
//!
//! The shore solves the shallow water equations on a grid: waves steepen over the rising sand,
//! break into rolling fronts, run up the beach and drain back. Foam is made where fronts roll, is
//! carried along and opens into lace. The open sea adds up waves of a measured spectrum.
//!
//! Only published mathematics, no code of others:
//! - the finite volumes follow Audusse et al. 2004 (still water stays still, no negative depth)
//!   with the fluxes of Harten, Lax and van Leer;
//! - the spectrum is TMA (Hughes 1984) with the directions of Hasselmann 1980, as Horvath 2015
//!   sums it up for films, added up as Tessendorf 2001 does.
//!
//! x runs along the shore and repeats after [`Beach::wide`]. z points from the sea to the land.
//! Still water has height 0.

use crate::math::{Luck, V3, hills, mix, noise, smooth, v3};
use crate::scene::{Kind, Mesh, Surface};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

const G: f32 = 9.81;
/// Less water than this, in metres, is a dry cell.
const DRY: f32 = 2e-4;
/// Seconds after which the lace starts from a fresh pattern, half a turn apart in two layers.
const FRESH: f32 = 9.0;

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Runs `row` for each row of all grids at once, on all processors.
fn rows<const N: usize>(
    grids: [&mut [f32]; N],
    wide: usize,
    row: impl Fn(usize, [&mut [f32]; N]) + Sync,
) {
    let count = grids.first().map_or(0, |g| g.len() / wide);
    let each = count.div_ceil(threads()).max(1);
    let mut left = grids;
    std::thread::scope(|s| {
        let row = &row;
        let mut first = 0;
        while first < count {
            let now = each.min(count - first);
            let mut part = Vec::with_capacity(N);
            left = left.map(|g| {
                let (a, b) = g.split_at_mut(now * wide);
                part.push(a);
                b
            });
            let Ok(part) = <[&mut [f32]; N]>::try_from(part) else {
                return;
            };
            let start = first;
            let work = move || {
                let mut part = part.map(|g| g.chunks_exact_mut(wide));
                for j in 0..now {
                    row(
                        start + j,
                        part.each_mut().map(|g| g.next().unwrap_or_default()),
                    );
                }
            };
            first += now;
            if first < count {
                s.spawn(work);
            } else {
                work();
            }
        }
    });
}

/// A stretch of shore and the swell that reaches it.
#[derive(Clone, Copy, Debug)]
pub struct Beach {
    /// Metres along the shore, after which everything repeats.
    pub wide: f32,
    /// Where the grid starts out at sea and where it ends on the land.
    pub sea: f32,
    pub land: f32,
    /// Cells along x and z.
    pub cells: (usize, usize),
    /// Height of the waves from trough to crest where the grid starts, and seconds between them.
    pub swell: f32,
    pub period: f32,
    /// Seconds until foam has faded to a third, and until the sand has dried to a third.
    pub foam: f32,
    pub drying: f32,
    pub seed: u64,
}

impl Default for Beach {
    fn default() -> Beach {
        Beach {
            wide: 24.0,
            sea: -16.0,
            land: 6.0,
            cells: (512, 448),
            swell: 0.34,
            period: 4.6,
            foam: 4.5,
            drying: 14.0,
            seed: 1,
        }
    }
}

/// Everything as rows along x, from the sea to the land. Cell (i, j) is at
/// x = (i + 0.5) / cells.0 * wide, z = sea + (j + 0.5) / cells.1 * (land - sea).
#[derive(Clone, Debug)]
pub struct Shore {
    pub beach: Beach,
    pub time: f32,
    /// Steps taken so far.
    pub steps: u32,
    /// Height of the sand, depth of the water, and its speed along x and z.
    pub sand: Vec<f32>,
    pub depth: Vec<f32>,
    pub along: Vec<f32>,
    pub inward: Vec<f32>,
    /// From 0 to 1: how much foam lies there, and how wildly the front of a wave rolls.
    pub foam: Vec<f32>,
    pub roll: Vec<f32>,
    /// The height to draw: as the waves are, but with the steep front of a broken wave as the
    /// slope of rolling water that it really is. And where that slope is, from 0 to 1.
    pub shown: Vec<f32>,
    pub front: Vec<f32>,
    /// Dark wet sand, and the thin shining film that is left for a moment.
    pub damp: Vec<f32>,
    pub film: Vec<f32>,
    /// How far the water has carried the foam's pattern, two layers of x and z in metres.
    pub carried: [Vec<f32>; 4],
    flow: [Vec<f32>; 2],
    height_before: Vec<f32>,
    cell: (f32, f32),
    still: f32,
    swells: Vec<Swell>,
    /// Where waves break a little sooner or later, so that a front is never one straight line.
    torn: Vec<f32>,
    /// Room for the next step, kept so that it need not be asked for again.
    spare: [Vec<f32>; 7],
}

#[derive(Clone, Copy, Debug)]
struct Swell {
    high: f32,
    across: f32,
    ahead: f32,
    turn: f32,
    start: f32,
}

/// What a face between two cells lets through.
struct Faces {
    mass: Vec<f32>,
    push_low: Vec<f32>,
    push_high: Vec<f32>,
    drift: Vec<f32>,
    low: [Vec<f32>; 2],
    high: [Vec<f32>; 2],
}

impl Faces {
    fn new(n: usize) -> Faces {
        let z = || vec![0.0; n];
        Faces {
            mass: z(),
            push_low: z(),
            push_high: z(),
            drift: z(),
            low: [z(), z()],
            high: [z(), z()],
        }
    }
}

/// Cells that are worked on together, so that the processor takes several at once.
const LANES: usize = 16;
type Lanes = [f32; LANES];

#[inline(always)]
fn lanes(g: &[f32], at: usize) -> Lanes {
    let mut l = [0.0; LANES];
    l.copy_from_slice(&g[at..at + LANES]);
    l
}
#[inline(always)]
fn more(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}
#[inline(always)]
fn less(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}
/// The smaller of two slopes, or none at a crest.
#[inline(always)]
fn least(a: f32, b: f32) -> f32 {
    more(0.0, less(a, b)) + less(0.0, more(a, b))
}
/// Where blocks of lanes start that cover `n` cells. The last ones may overlap.
fn blocks(n: usize) -> impl Iterator<Item = usize> {
    (0..n.div_ceil(LANES)).map(move |b| (b * LANES).min(n - LANES))
}

/// Rows of height, depth, speed through the face, speed beside it, for the two cells on each side.
type Four<'a> = [[&'a [f32]; 4]; 4];

fn faces(out: &mut Faces, n: usize, c: Four) {
    for at in blocks(n) {
        let q = c.map(|r| r.map(|g| lanes(g, at)));
        let mut o = [[0.0f32; LANES]; 8];
        for i in 0..LANES {
            let mut l = [0.0f32; 4];
            let mut r = [0.0f32; 4];
            for g in 0..4 {
                let (a, b, c, d) = (q[0][g][i], q[1][g][i], q[2][g][i], q[3][g][i]);
                l[g] = b + 0.5 * least(b - a, c - b);
                r[g] = c - 0.5 * least(c - b, d - c);
            }
            let (hl, hr) = (more(l[1], 0.0), more(r[1], 0.0));
            let (bl, br) = (l[0] - hl, r[0] - hr);
            let b = more(bl, br);
            let (sl, sr) = (more(l[0] - b, 0.0), more(r[0] - b, 0.0));
            let (cl, cr) = ((G * sl).sqrt(), (G * sr).sqrt());
            let (ul, ur) = (l[2], r[2]);
            let a = less(less(ul - cl, ur - cr), 0.0);
            let z = more(more(ul + cl, ur + cr), 0.0);
            let k = 1.0 / more(z - a, 1e-6);
            let (ml, mr) = (sl * ul, sr * ur);
            let m = (z * ml - a * mr + a * z * (sr - sl)) * k;
            let (pl, pr) = (ml * ul + 0.5 * G * sl * sl, mr * ur + 0.5 * G * sr * sr);
            let p = (z * pl - a * pr + a * z * (mr - ml)) * k;
            o[0][i] = m;
            o[1][i] = p + 0.5 * G * (hl * hl - sl * sl);
            o[2][i] = p + 0.5 * G * (hr * hr - sr * sr);
            o[3][i] = more(m, 0.0) * l[3] + less(m, 0.0) * r[3];
            o[4][i] = hl;
            o[5][i] = bl;
            o[6][i] = hr;
            o[7][i] = br;
        }
        let [low_h, low_b] = &mut out.low;
        let [high_h, high_b] = &mut out.high;
        let to = [
            &mut out.mass,
            &mut out.push_low,
            &mut out.push_high,
            &mut out.drift,
            low_h,
            low_b,
            high_h,
            high_b,
        ];
        for (to, o) in to.into_iter().zip(&o) {
            to[at..at + LANES].copy_from_slice(o);
        }
    }
}

impl Shore {
    /// `sand` is the height of the ground at x and z. It should be the same at x = 0 and x = wide.
    pub fn new(beach: Beach, sand: impl Fn(f32, f32) -> f32 + Sync) -> Shore {
        let (w, h) = (
            beach.cells.0.clamp(LANES, 4096),
            beach.cells.1.clamp(LANES, 4096),
        );
        let beach = Beach {
            cells: (w, h),
            ..beach
        };
        let cell = (beach.wide / w as f32, (beach.land - beach.sea) / h as f32);
        let none = || vec![0.0f32; w * h];
        let mut ground = none();
        rows([&mut ground], w, |j, [g]| {
            for (i, v) in g.iter_mut().enumerate() {
                let x = (i as f32 + 0.5) * cell.0;
                *v = sand(x, beach.sea + (j as f32 + 0.5) * cell.1);
            }
        });
        let still = (-ground[..w].iter().sum::<f32>() / w as f32).max(0.05);
        let depth: Vec<f32> = ground.iter().map(|b| (-b).max(0.0)).collect();
        let mut torn = none();
        rows([&mut torn], w, |j, [g]| {
            let seed = beach.seed as f32 * 3.1;
            for (i, v) in g.iter_mut().enumerate() {
                let (x, z) = (i as f32 * cell.0, j as f32 * cell.1 * 1.1);
                *v = 0.75 + 0.5 * around(x, z, beach.wide, 1.3, seed);
            }
        });
        let start: Vec<f32> = depth.iter().zip(&ground).map(|(d, b)| d + b).collect();
        let mut luck = Luck::new(beach.seed);
        let speed = (G * still).sqrt();
        // A few trains of waves that come in a little askew and meet each other.
        let swells = [
            (1.0, 0.0, 1.0),
            (0.42, 1.0, 1.31),
            (0.36, -1.0, 0.83),
            (0.22, 2.0, 1.9),
        ]
        .map(|(high, askew, faster)| {
            let turn = TAU / beach.period * faster;
            let across = askew * TAU / beach.wide;
            let ahead = ((turn / speed).powi(2) - across * across).max(0.01).sqrt();
            let start = luck.one() * TAU;
            Swell {
                high: high * beach.swell,
                across,
                ahead,
                turn,
                start,
            }
        })
        .to_vec();
        Shore {
            beach,
            time: 0.0,
            steps: 0,
            height_before: start.clone(),
            shown: start,
            sand: ground,
            depth,
            along: none(),
            inward: none(),
            foam: none(),
            roll: none(),
            front: none(),
            damp: none(),
            film: none(),
            carried: [none(), none(), none(), none()],
            flow: [none(), none()],
            cell,
            still,
            swells,
            torn,
            spare: [none(), none(), none(), none(), none(), none(), none()],
        }
    }

    /// A shore whose waves have run for `seconds` already. Most of that time passes on coarse
    /// grids, and only the last of it on the fine one, which takes a tenth of the work.
    pub fn ready(beach: Beach, sand: impl Fn(f32, f32) -> f32 + Sync, seconds: f32) -> Shore {
        let mut fine = Shore::new(beach, &sand);
        let (w, h) = fine.beach.cells;
        let mut before: Option<Shore> = None;
        for (coarser, last) in [(4, 4.2), (2, 1.2)] {
            let cells = (w / coarser, h / coarser);
            let until = seconds - last;
            if cells.0 < 48 || cells.1 < 48 || until <= 0.0 {
                continue;
            }
            let mut now = Shore::new(Beach { cells, ..beach }, &sand);
            (now.still, now.swells) = (fine.still, fine.swells.clone());
            if let Some(before) = &before {
                now.take_over(before);
            }
            now.go_on(until - now.time);
            before = Some(now);
        }
        if let Some(before) = &before {
            fine.take_over(before);
        }
        fine.go_on(seconds - fine.time);
        fine
    }

    /// Goes on from where a shore with another grid is.
    fn take_over(&mut self, from: &Shore) {
        let (w, cell) = (self.beach.cells.0, self.cell);
        let to_cell = (cell.0 / from.cell.0, cell.1 / from.cell.1);
        let take = |grid: &[f32], i: usize, j: usize| {
            let (x, z) = ((i as f32 + 0.5) * to_cell.0, (j as f32 + 0.5) * to_cell.1);
            let ((w, h), z) = (from.beach.cells, (z - 0.5).max(0.0));
            let (four, fx, fz) = corners(w, h, x - 0.5, z);
            let [a, b, c, d] = four.map(|k| grid[k]);
            mix(mix(a, b, fx), mix(c, d, fx), fz)
        };
        let Shore {
            sand,
            depth,
            flow: [fx, fz],
            along,
            inward,
            height_before,
            ..
        } = self;
        let sand = &*sand;
        rows(
            [depth, fx, fz, along, inward, height_before],
            w,
            |j, [deep, fx, fz, u, v, top]| {
                for i in 0..w {
                    // The top of the water is smooth, its depth over the finer sand is not.
                    let thick = take(&from.depth, i, j);
                    let ground = sand[j * w + i];
                    let d = if thick > 0.02 {
                        take(&from.sand, i, j) + thick - ground
                    } else {
                        thick
                    };
                    let d = d.max(0.0);
                    (u[i], v[i]) = (take(&from.along, i, j), take(&from.inward, i, j));
                    (deep[i], fx[i], fz[i], top[i]) = (d, u[i] * d, v[i] * d, ground + d);
                }
            },
        );
        let [a, b, c, d] = &mut self.carried;
        let old = [&from.foam, &from.roll, &from.damp, &from.film];
        let [foam, roll, damp, film] = old;
        rows(
            [
                &mut self.foam,
                &mut self.roll,
                &mut self.damp,
                &mut self.film,
            ],
            w,
            |j, row| {
                for (to, grid) in row.into_iter().zip([foam, roll, damp, film]) {
                    to.iter_mut()
                        .enumerate()
                        .for_each(|(i, v)| *v = take(grid, i, j));
                }
            },
        );
        rows([a, b, c, d], w, |j, row| {
            for (to, grid) in row.into_iter().zip(&from.carried) {
                to.iter_mut()
                    .enumerate()
                    .for_each(|(i, v)| *v = take(grid, i, j));
            }
        });
        self.time = from.time;
    }

    /// The waves that come in from the sea, in metres above still water.
    pub fn incoming(&self, x: f32, z: f32, time: f32) -> f32 {
        let begin = smooth(0.0, self.beach.period * 0.7, time);
        let d = z - self.beach.sea;
        self.swells
            .iter()
            .map(|s| {
                let a = s.ahead * d + s.across * x - s.turn * time + s.start;
                // Narrow crests and long flat troughs, as swell has in shallow water.
                let c = 0.5 + 0.5 * a.cos();
                s.high * (c * c * c - 0.3125)
            })
            .sum::<f32>()
            * begin
    }

    /// Moves the water on by `seconds`.
    pub fn go_on(&mut self, seconds: f32) {
        let mut left = seconds;
        while left > 1e-5 {
            // Foam and sand need no smaller steps than a picture.
            let now = left.min(1.0 / 30.0);
            let mut water = now;
            while water > 1e-6 {
                let step = self.longest_step().min(water);
                self.water(step);
                water -= step;
            }
            self.foam(now);
            left -= now;
        }
        self.show();
    }

    /// Works out [`Shore::shown`] and [`Shore::front`].
    fn show(&mut self) {
        let (w, h) = self.beach.cells;
        let (dx, dz) = self.cell;
        let (sand, depth) = (&self.sand, &self.depth);
        let mut steep = vec![0.0f32; w * h];
        rows([&mut steep], w, |j, [s]| {
            let (up, down) = (if j + 1 < h { w } else { 0 }, if j > 0 { w } else { 0 });
            for (i, s) in s.iter_mut().enumerate() {
                let at = j * w + i;
                let top = |k: usize| sand[k] + depth[k];
                let (east, west) = (j * w + (i + 1) % w, j * w + (i + w - 1) % w);
                let x = (top(east) - top(west)) / (2.0 * dx);
                let z = (top(at + up) - top(at - down)) / (2.0 * dz);
                // Only where the sea's side is the higher one, and there is water.
                *s = if depth[at] > DRY {
                    smooth(0.13, 0.36, (x * x + z * z).sqrt())
                } else {
                    0.0
                };
                *s *= smooth(0.006, 0.03, depth[at].max(depth[at - down]));
            }
        });
        // A roller is about three times as long as it is high.
        let reach = (0.22 / dx.min(dz)).round().clamp(1.0, 24.0) as usize;
        blur(&mut steep, w, h, reach);
        blur(&mut steep, w, h, reach);
        let mut soft: Vec<f32> = self.height_before.clone();
        blur(&mut soft, w, h, reach);
        blur(&mut soft, w, h, reach);
        rows([&mut self.shown, &mut self.front], w, |j, [e, f]| {
            for i in 0..w {
                let at = j * w + i;
                let k = smooth(0.002, 0.05, steep[at]);
                let top = sand[at] + depth[at];
                e[i] = mix(top, soft[at].max(sand[at]), k);
                f[i] = k;
            }
        });
    }

    fn longest_step(&self) -> f32 {
        let fastest = self
            .depth
            .iter()
            .zip(&self.along)
            .zip(&self.inward)
            .map(|((h, u), v)| u.abs().max(v.abs()) + (G * h).sqrt())
            .fold(0.1f32, f32::max);
        0.4 * self.cell.0.min(self.cell.1) / fastest
    }

    /// Two looks ahead, averaged.
    fn water(&mut self, dt: f32) {
        let [b0, b1, b2, ..] = &mut self.spare;
        b0.copy_from_slice(&self.depth);
        b1.copy_from_slice(&self.flow[0]);
        b2.copy_from_slice(&self.flow[1]);
        self.half(dt);
        self.half(dt);
        let w = self.beach.cells.0;
        let before = &self.spare;
        let [fx, fz] = &mut self.flow;
        rows([&mut self.depth, fx, fz], w, |j, [h, x, z]| {
            let at = j * w;
            for i in 0..w {
                h[i] = 0.5 * (h[i] + before[0][at + i]);
                x[i] = 0.5 * (x[i] + before[1][at + i]);
                z[i] = 0.5 * (z[i] + before[2][at + i]);
            }
        });
        self.edges(dt);
        self.speeds();
        self.time += dt;
        self.steps += 1;
    }

    fn speeds(&mut self) {
        let w = self.beach.cells.0;
        let depth = &self.depth;
        let [fx, fz] = &mut self.flow;
        rows(
            [&mut self.along, &mut self.inward, fx, fz],
            w,
            |j, [u, v, x, z]| {
                let (h, u, v) = (&depth[j * w..][..w], &mut u[..w], &mut v[..w]);
                let (x, z) = (&mut x[..w], &mut z[..w]);
                for i in 0..w {
                    // Almost dry cells would get wild speeds from dividing by almost nothing.
                    let d = h[i] / (h[i] * h[i] + (4.0 * DRY - h[i]).max(0.0) * DRY + 1e-12);
                    // Water does not run much faster than three times its own waves.
                    let most = 3.0 * (G * h[i]).sqrt() + 0.3;
                    u[i] = (x[i] * d).max(-most).min(most);
                    v[i] = (z[i] * d).max(-most).min(most);
                    x[i] = u[i] * h[i];
                    z[i] = v[i] * h[i];
                }
            },
        );
    }

    /// One plain step.
    fn half(&mut self, dt: f32) {
        let (w, h) = self.beach.cells;
        self.speeds();
        let (sand, depth, u, v) = (&self.sand, &self.depth, &self.along, &self.inward);
        let [_, _, _, kept @ ..] = &mut self.spare;
        let [mut height, mut nh, mut nx, mut nz] = kept.each_mut().map(std::mem::take);
        rows([&mut height], w, |j, [e]| {
            for i in 0..w {
                e[i] = sand[j * w + i] + depth[j * w + i];
            }
        });
        let tops = height;
        let height = &tops;
        let (kx, kz) = (dt / self.cell.0, dt / self.cell.1);
        let flow = &self.flow;
        std::thread::scope(|s| {
            let each = h.div_ceil(threads());
            let parts = nh
                .chunks_mut(each * w)
                .zip(nx.chunks_mut(each * w))
                .zip(nz.chunks_mut(each * w))
                .enumerate();
            for (t, ((nh, nx), nz)) in parts {
                s.spawn(move || {
                    let first = t * each;
                    let row = |g: &'_ [f32], j: isize| {
                        let at = j.clamp(0, h as isize - 1) as usize * w;
                        at..(at + w).min(g.len())
                    };
                    let z_faces = |out: &mut Faces, j: isize| {
                        let r = |k: isize| {
                            let at = row(height, j + k);
                            [
                                &height[at.clone()],
                                &depth[at.clone()],
                                &v[at.clone()],
                                &u[at],
                            ]
                        };
                        faces(out, w, [r(-2), r(-1), r(0), r(1)]);
                    };
                    let (mut below, mut above, mut side) =
                        (Faces::new(w), Faces::new(w), Faces::new(w + 1));
                    let mut pad = [const { Vec::new() }; 4];
                    z_faces(&mut below, first as isize);
                    for k in 0..nh.len() / w {
                        let j = first + k;
                        z_faces(&mut above, j as isize + 1);
                        for (p, g) in pad.iter_mut().zip([height, depth, u, v]) {
                            let g = &g[j * w..][..w];
                            p.clear();
                            p.extend_from_slice(&g[w - 2..]);
                            p.extend_from_slice(g);
                            p.extend_from_slice(&g[..2]);
                        }
                        let r = |k: usize| [&pad[0][k..], &pad[1][k..], &pad[2][k..], &pad[3][k..]];
                        faces(&mut side, w + 1, [r(0), r(1), r(2), r(3)]);
                        let (h, x, z) = (
                            &mut nh[k * w..][..w],
                            &mut nx[k * w..][..w],
                            &mut nz[k * w..][..w],
                        );
                        for at in blocks(w) {
                            let all = j * w + at;
                            let f = |g: &[f32]| lanes(g, at);
                            let (hl, hr) = (f(&side.high[0]), lanes(&side.low[0], at + 1));
                            let (bl, br) = (f(&side.high[1]), lanes(&side.low[1], at + 1));
                            let (ha, hb) = (f(&below.high[0]), f(&above.low[0]));
                            let (ba, bb) = (f(&below.high[1]), f(&above.low[1]));
                            let (m0, m1) = (f(&side.mass), lanes(&side.mass, at + 1));
                            let (n0, n1) = (f(&below.mass), f(&above.mass));
                            let (p0, p1) = (f(&side.push_high), lanes(&side.push_low, at + 1));
                            let (q0, q1) = (f(&below.push_high), f(&above.push_low));
                            let (d0, d1) = (f(&side.drift), lanes(&side.drift, at + 1));
                            let (e0, e1) = (f(&below.drift), f(&above.drift));
                            let (old, ox, oz) = (
                                lanes(depth, all),
                                lanes(&flow[0], all),
                                lanes(&flow[1], all),
                            );
                            let (us, vs) = (lanes(u, all), lanes(v, all));
                            let mut o = [[0.0f32; LANES]; 3];
                            for i in 0..LANES {
                                let slope_x = 0.5 * G * (hl[i] + hr[i]) * (bl[i] - br[i]);
                                let slope_z = 0.5 * G * (ha[i] + hb[i]) * (ba[i] - bb[i]);
                                let deep = old[i] - kx * (m1[i] - m0[i]) - kz * (n1[i] - n0[i]);
                                let deep = more(deep, 0.0);
                                let fx =
                                    ox[i] - kx * (p1[i] - p0[i] - slope_x) - kz * (e1[i] - e0[i]);
                                let fz =
                                    oz[i] - kz * (q1[i] - q0[i] - slope_z) - kx * (d1[i] - d0[i]);
                                // The sand holds thin water back.
                                let fast = (us[i] * us[i] + vs[i] * vs[i]).sqrt();
                                let hold = 1.0 / (1.0 + dt * 0.007 * fast / (deep + 2e-4));
                                let hold = if deep > DRY * 0.2 { hold } else { 0.0 };
                                o[0][i] = deep;
                                o[1][i] = fx * hold;
                                o[2][i] = fz * hold;
                            }
                            h[at..at + LANES].copy_from_slice(&o[0]);
                            x[at..at + LANES].copy_from_slice(&o[1]);
                            z[at..at + LANES].copy_from_slice(&o[2]);
                        }
                        std::mem::swap(&mut below, &mut above);
                    }
                });
            }
        });
        let depth = std::mem::replace(&mut self.depth, nh);
        let [x, z] = std::mem::replace(&mut self.flow, [nx, nz]);
        let [_, _, _, kept @ ..] = &mut self.spare;
        *kept = [tops, depth, x, z];
    }

    /// Lets the swell in at the sea's side, and what runs back out.
    fn edges(&mut self, dt: f32) {
        let w = self.beach.cells.0;
        let zone = (self.beach.period * (G * self.still).sqrt() * 0.16 / self.cell.1) as usize;
        let zone = zone.clamp(6, self.beach.cells.1 / 4);
        for j in 0..zone {
            let z = self.beach.sea + (j as f32 + 0.5) * self.cell.1;
            let t = 1.0 - j as f32 / zone as f32;
            let pull = if j < 2 {
                1.0
            } else {
                (dt * 26.0 * t * t * t).min(1.0)
            };
            for i in 0..w {
                let at = j * w + i;
                let up = self.incoming((i as f32 + 0.5) * self.cell.0, z, self.time + dt);
                let still = (-self.sand[at]).max(0.02);
                let deep = (still + up).max(0.01);
                let push = up * (G * still).sqrt();
                self.depth[at] += (deep - self.depth[at]) * pull;
                self.flow[0][at] *= 1.0 - pull;
                self.flow[1][at] += (push - self.flow[1][at]) * pull;
            }
        }
    }

    fn foam(&mut self, dt: f32) {
        let (w, h) = self.beach.cells;
        let (dx, dz) = self.cell;
        let old = (self.foam.clone(), self.roll.clone(), self.carried.clone());
        let (depth, sand, u, v) = (&self.depth, &self.sand, &self.along, &self.inward);
        let before = &self.height_before;
        // Each layer of the pattern begins anew when it does not show.
        let turn = (self.time / FRESH).fract();
        let next = ((self.time + dt) / FRESH).fract();
        let anew = [next < turn, (next + 0.5).fract() < (turn + 0.5).fract()];
        let fade = (-dt / self.beach.foam).exp();
        let calmer = (-dt / 0.55).exp();
        let [c0, c1, c2, c3] = &mut self.carried;
        let torn = &self.torn;
        rows(
            [&mut self.foam, &mut self.roll, c0, c1, c2, c3],
            w,
            |j, [foam, roll, c0, c1, c2, c3]| {
                for i in 0..w {
                    let at = j * w + i;
                    let (us, vs) = (u[at], v[at]);
                    let from = (i as f32 - us * dt / dx, j as f32 - vs * dt / dz);
                    let (four, fx, fy) = corners(w, h, from.0, from.1);
                    let take = |g: &[f32]| {
                        let [a, b, c, d] = four.map(|k| g[k]);
                        mix(mix(a, b, fx), mix(c, d, fx), fy)
                    };
                    let deep = depth[at];
                    let wave = (G * deep.max(0.004)).sqrt();
                    let rising = (sand[at] + deep - before[at]) / dt;
                    let east = at - i + (i + 1) % w;
                    let west = at - i + (i + w - 1) % w;
                    let (up, down) = (
                        at + if j + 1 < h { w } else { 0 },
                        at - if j > 0 { w } else { 0 },
                    );
                    let squeeze =
                        -((u[east] - u[west]) / (2.0 * dx) + (v[up] - v[down]) / (2.0 * dz));
                    // A front breaks when it rises a good part as fast as it runs.
                    let torn = torn[at];
                    let breaks = smooth(0.22, 0.6, rising / wave * torn)
                        * smooth(0.4, 2.2, squeeze)
                        * smooth(0.012, 0.05, deep);
                    // The tip of water that runs up dry sand pushes a line of foam ahead.
                    let tip = smooth(0.35, 1.0, (us * us + vs * vs).sqrt())
                        * smooth(0.0, 1.2, squeeze)
                        * smooth(0.0006, 0.003, deep)
                        * (1.0 - smooth(0.02, 0.05, deep));
                    let wild = (take(&old.1) * calmer + breaks * dt * 9.0).min(1.0);
                    // Foam that the water leaves on the sand sinks in.
                    let lost = if deep < 0.0012 {
                        (-dt / 1.3).exp()
                    } else {
                        1.0
                    };
                    let now = take(&old.0) * fade * lost;
                    let more = (wild * 2.6 + tip * 0.35) * dt * 2.2;
                    foam[i] = (now + more * (1.0 - now)).clamp(0.0, 1.0);
                    roll[i] = if deep < DRY { 0.0 } else { wild };
                    let go = (us * dt, vs * dt);
                    let keep = [!anew[0], !anew[1]].map(|k| if k { 1.0 } else { 0.0 });
                    c0[i] = (take(&old.2[0]) + go.0) * keep[0];
                    c1[i] = (take(&old.2[1]) + go.1) * keep[0];
                    c2[i] = (take(&old.2[2]) + go.0) * keep[1];
                    c3[i] = (take(&old.2[3]) + go.1) * keep[1];
                }
            },
        );
        let dries = (-dt / self.beach.drying).exp();
        let sinks = (-dt / 2.6).exp();
        rows(
            [&mut self.damp, &mut self.film, &mut self.height_before],
            w,
            |j, [damp, film, e]| {
                for i in 0..w {
                    let at = j * w + i;
                    let wet = smooth(DRY, DRY * 6.0, depth[at]);
                    damp[i] = (damp[i] * dries).max(wet);
                    film[i] = (film[i] * sinks).max(wet);
                    e[i] = sand[at] + depth[at];
                }
            },
        );
    }

    /// A grid's value at x and z. Use it with the grids of this shore.
    pub fn at(&self, grid: &[f32], x: f32, z: f32) -> f32 {
        let (w, h) = self.beach.cells;
        let (i, j) = (
            x / self.cell.0 - 0.5,
            (z - self.beach.sea) / self.cell.1 - 0.5,
        );
        rounded(grid, w, h, i, j)
    }

    /// Where a steep front rolls, from 0 to 1. Between such places it still stands as clear water.
    fn broken(&self, x: f32, z: f32) -> f32 {
        let own = around(
            x,
            z * 0.3,
            self.beach.wide,
            1.7,
            self.beach.seed as f32 * 1.7 + 9.0,
        ) + 0.35 * around(x, z, self.beach.wide, 0.35, 4.0);
        smooth(0.28, 0.62, self.at(&self.roll, x, z) + (own - 0.68) * 1.3)
    }

    /// How much of the surface is foam at x and z, sharper than the grid: above 0.5 there is
    /// foam, and the more above, the thicker.
    /// `step` is how far apart the places are that are asked for: finer holes are left out.
    pub fn lace(&self, x: f32, z: f32, step: f32) -> f32 {
        let foam = self.at(&self.foam, x, z).clamp(0.0, 1.0);
        // The rolling front is white all over.
        let foam = foam.max(smooth(0.05, 0.5, self.at(&self.front, x, z)) * self.broken(x, z));
        if foam < 0.02 {
            return 0.0;
        }
        let turn = (self.time / FRESH).fract();
        // The first layer shows most in the middle of its turn.
        let first = 1.0 - (2.0 * turn - 1.0).abs();
        let first = smooth(0.25, 0.75, first);
        let [a, b, c, d] = [0, 1, 2, 3].map(|k| self.at(&self.carried[k], x, z));
        let mut holes = 0.0;
        for (weight, dx, dz, by) in [(first, a, b, 0.0), (1.0 - first, c, d, 31.7)] {
            if weight > 0.001 {
                holes += weight * open_cells(x - dx + by, z - dz + by * 1.7, step);
            }
        }
        // Thick foam is closed. As it thins, holes open until only threads are left.
        foam * 1.2 + 0.06 - holes * mix(1.0, 0.5, smooth(0.6, 1.0, foam))
    }
}

/// The mean over `reach` cells to each side, along x and then along z.
fn blur(g: &mut Vec<f32>, w: usize, h: usize, reach: usize) {
    let part = 1.0 / (2 * reach + 1) as f32;
    let mut side = vec![0.0f32; w * h];
    let from = &*g;
    rows([&mut side], w, |j, [out]| {
        let r = &from[j * w..][..w];
        let mut sum: f32 = (0..=2 * reach).map(|i| r[(i + w * 32 - reach) % w]).sum();
        for (i, o) in out.iter_mut().enumerate() {
            *o = sum * part;
            sum += r[(i + reach + 1) % w] - r[(i + w * 32 - reach) % w];
        }
    });
    rows([g], w, |j, [out]| {
        out.fill(0.0);
        for k in 0..=2 * reach {
            let j = (j + k).saturating_sub(reach).min(h - 1);
            out.iter_mut()
                .zip(&side[j * w..][..w])
                .for_each(|(o, v)| *o += v * part);
        }
    });
}

/// The four cells around a place in a grid that repeats in x, and where it lies between them.
#[inline(always)]
fn corners(w: usize, h: usize, x: f32, y: f32) -> ([usize; 4], f32, f32) {
    let (i, j) = (x.floor(), y.clamp(0.0, h as f32 - 1.001));
    let (fx, fy) = (x - i, j - j.floor());
    let i = (i as isize).rem_euclid(w as isize) as usize;
    let (i2, j) = (if i + 1 == w { 0 } else { i + 1 }, j as usize);
    (
        [j * w + i, j * w + i2, (j + 1) * w + i, (j + 1) * w + i2],
        fx,
        fy,
    )
}

/// A soft curve through four by four cells of a grid that repeats in x.
fn rounded(g: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (i, j) = (x.floor(), y.floor());
    let curve = |t: f32| {
        let (t2, t3) = (t * t, t * t * t);
        [
            (1.0 - t).powi(3) / 6.0,
            (3.0 * t3 - 6.0 * t2 + 4.0) / 6.0,
            (-3.0 * t3 + 3.0 * t2 + 3.0 * t + 1.0) / 6.0,
            t3 / 6.0,
        ]
    };
    let (cx, cy) = (curve(x - i), curve(y - j));
    let (i, j) = (i as isize, j as isize);
    let mut sum = 0.0;
    for (b, wy) in cy.iter().enumerate() {
        let row = (j + b as isize - 1).clamp(0, h as isize - 1) as usize * w;
        for (a, wx) in cx.iter().enumerate() {
            sum += g[row + (i + a as isize - 1).rem_euclid(w as isize) as usize] * wx * wy;
        }
    }
    sum
}

/// Noise over the shore that fits together where x repeats.
fn around(x: f32, z: f32, wide: f32, size: f32, seed: f32) -> f32 {
    let t = x / wide * TAU;
    let r = wide / TAU / size;
    noise(v3(t.cos() * r + 40.0, z / size + seed, t.sin() * r + 40.0))
}

/// The rounded cells of thin foam: 0 on the walls between them, toward 1 in the middle.
fn open_cells(x: f32, z: f32, step: f32) -> f32 {
    // Cells are bent and of different sizes.
    let bend = 0.05;
    let wx = x
        + bend * (noise(v3(x * 9.0, z * 9.0, 3.0)) - 0.5) * 2.0
        + 0.22 * (noise(v3(x * 2.1, z * 2.1, 8.0)) - 0.5);
    let wz = z
        + bend * (noise(v3(x * 9.0, z * 9.0, 13.0)) - 0.5) * 2.0
        + 0.22 * (noise(v3(x * 2.1, z * 2.1, 18.0)) - 0.5);
    // What is finer than the steps becomes its own mean.
    let cells = |size: f32, dx: f32, dz: f32| {
        let seen = 1.0 - smooth(0.2, 0.5, step / size);
        if seen > 0.0 {
            mix(0.45, walls(wx / size + dx, wz / size + dz), seen)
        } else {
            0.45
        }
    };
    let large = cells(0.30, 0.0, 0.0);
    let middle = cells(0.105, 7.3, 1.9);
    let small = cells(0.038, 2.7, 5.1);
    let patch = hills(v3(x * 1.1, z * 1.1, 5.0), 3);
    (large * 0.62 + middle * 0.36 + small * 0.16 + (patch - 0.5) * 0.9).clamp(0.0, 1.3)
}

/// 0 on the walls between scattered points, about 1 far from them.
fn walls(x: f32, z: f32) -> f32 {
    let (i, j) = (x.floor(), z.floor());
    let (mut one, mut two) = (9.0f32, 9.0f32);
    for b in -1..=1 {
        for a in -1..=1 {
            let (p, q) = (i as i32 + a, j as i32 + b);
            let mut k = (p as u32).wrapping_mul(0x9E37_79B1) ^ (q as u32).wrapping_mul(0x85EB_CA77);
            k = (k ^ (k >> 15)).wrapping_mul(0x2C1B_3C6D);
            k ^= k >> 13;
            let px = p as f32 + 0.1 + 0.8 * (k & 0xffff) as f32 / 65535.0;
            let pz = q as f32 + 0.1 + 0.8 * (k >> 16) as f32 / 65535.0;
            let d = ((px - x).powi(2) + (pz - z).powi(2)).sqrt();
            if d < one {
                (one, two) = (d, one);
            } else {
                two = two.min(d);
            }
        }
    }
    smooth(0.02, 0.75, two - one)
}

/// Wind and water of the open sea.
#[derive(Clone, Copy, Debug)]
pub struct Wind {
    /// Metres each second, and over how many metres of water it has blown.
    pub speed: f32,
    pub reach: f32,
    /// Depth of the sea in metres.
    pub depth: f32,
    /// Which way it blows: 0 toward the land, in radians.
    pub turn: f32,
    /// How pointed the crests are, 0 to 1.
    pub chop: f32,
    pub seed: u64,
}

impl Default for Wind {
    fn default() -> Wind {
        Wind {
            speed: 6.0,
            reach: 40_000.0,
            depth: 12.0,
            turn: 0.5,
            chop: 0.8,
            seed: 7,
        }
    }
}

const SIDE: usize = 128;

/// One square of sea that repeats, for waves of one range of lengths.
#[derive(Clone, Debug)]
struct Square {
    size: f32,
    start: Vec<[f32; 2]>,
    turn: Vec<f32>,
    /// Height, and how far crests are drawn together along x and z.
    made: [Vec<f32>; 3],
}

/// Open sea as waves of a spectrum, all lengths from a hand to a house.
#[derive(Clone, Debug)]
pub struct Sea {
    pub wind: Wind,
    squares: Vec<Square>,
}

impl Sea {
    pub fn new(wind: Wind) -> Sea {
        let mut luck = Luck::new(wind.seed);
        let sizes = [97.0f32, 13.1, 1.9];
        let squares = (0..sizes.len())
            .map(|s| {
                let size = sizes[s];
                let step = TAU / size;
                // Each square takes the waves that the larger one is too coarse for.
                let low = if s == 0 {
                    step * 0.5
                } else {
                    TAU / sizes[s - 1] * SIDE as f32 * 0.25
                };
                let high = step * SIDE as f32 * if s + 1 < sizes.len() { 0.25 } else { 0.5 };
                let mut start = vec![[0.0; 2]; SIDE * SIDE];
                let mut turn = vec![0.0; SIDE * SIDE];
                for j in 0..SIDE {
                    for i in 0..SIDE {
                        let (kx, kz) = (wave(i) * step, wave(j) * step);
                        let k = (kx * kx + kz * kz).sqrt();
                        let (a, b) = (gauss(&mut luck), gauss(&mut luck));
                        if k < low || k >= high {
                            continue;
                        }
                        let at = j * SIDE + i;
                        let big = (power(&wind, k, kx.atan2(kz)) * step * step * 0.25).sqrt();
                        start[at] = [a * big, b * big];
                        turn[at] = pace(k, wind.depth);
                    }
                }
                let none = || vec![0.0; SIDE * SIDE];
                Square {
                    size,
                    start,
                    turn,
                    made: [none(), none(), none()],
                }
            })
            .collect();
        let mut sea = Sea { wind, squares };
        sea.at_time(0.0);
        sea
    }

    /// Adds up all waves for this moment. About a millisecond.
    pub fn at_time(&mut self, time: f32) {
        std::thread::scope(|s| {
            for q in &mut self.squares {
                s.spawn(move || q.add_up(time));
            }
        });
    }

    /// How far the point of the surface at rest at x and z is moved. `near` from 0 to 1 takes the
    /// long waves out, for shallow water where the shore makes its own.
    pub fn moved(&self, x: f32, z: f32, far: f32, near: f32) -> V3 {
        let mut sum = V3::ZERO;
        for (n, q) in self.squares.iter().enumerate() {
            // Waves smaller than what can be seen from `far` only flicker.
            let seen = 1.0 - smooth(0.3, 2.2, far * 0.0022 / (q.size / 24.0));
            let calm = [1.0 - near, 1.0 - 0.75 * near, 1.0 - 0.45 * near][n.min(2)];
            if seen * calm <= 0.0 {
                continue;
            }
            let c = SIDE as f32 / q.size;
            let (i, j) = (x * c, (z * c).rem_euclid(SIDE as f32));
            let get = |g: &[f32]| wrapped(g, i, j);
            let chop = self.wind.chop;
            let p = v3(
                -chop * get(&q.made[1]),
                get(&q.made[0]),
                -chop * get(&q.made[2]),
            );
            sum += p * (seen * calm);
        }
        sum
    }
}

fn wrapped(g: &[f32], x: f32, y: f32) -> f32 {
    let (i, j) = (x.floor(), y.floor());
    let (fx, fy) = (x - i, y - j);
    let m = SIDE as i32 - 1;
    let (i, j) = (i as i32, j as i32);
    let at = |a: i32, b: i32| g[((j + b) & m) as usize * SIDE + ((i + a) & m) as usize];
    mix(mix(at(0, 0), at(1, 0), fx), mix(at(0, 1), at(1, 1), fx), fy)
}

fn wave(i: usize) -> f32 {
    if i < SIDE / 2 {
        i as f32
    } else {
        i as f32 - SIDE as f32
    }
}

fn gauss(l: &mut Luck) -> f32 {
    (-2.0 * (1.0 - l.one()).max(1e-7).ln()).sqrt() * (TAU * l.one()).cos()
}

/// How fast waves of this length swing, in radians each second.
fn pace(k: f32, depth: f32) -> f32 {
    ((G * k + 7.4e-5 * k * k * k) * (k * depth).min(20.0).tanh()).sqrt()
}

/// The TMA spectrum over the two parts of k.
fn power(wind: &Wind, k: f32, way: f32) -> f32 {
    let w = pace(k, wind.depth);
    let (u, f) = (wind.speed.max(0.5), wind.reach.max(100.0));
    let peak = 22.0 * (G * G / (u * f)).powf(1.0 / 3.0);
    let alpha = 0.076 * (u * u / (f * G)).powf(0.22);
    let wide = if w <= peak { 0.07 } else { 0.09 };
    let r = (-(w - peak).powi(2) / (2.0 * wide * wide * peak * peak)).exp();
    let s = alpha * G * G / w.powi(5) * (-1.25 * (peak / w).powi(4)).exp() * 3.3f32.powf(r);
    // Shallow water holds less.
    let d = w * (wind.depth / G).sqrt();
    let shallow = if d <= 1.0 {
        0.5 * d * d
    } else {
        1.0 - 0.5 * (2.0 - d).max(0.0).powi(2)
    };
    // Long waves keep to the wind, short ones spread.
    let spread = if w <= peak {
        6.97 * (w / peak).powf(4.06)
    } else {
        9.77 * (w / peak).powf(-2.33 - 1.45 * (u * peak / G - 1.17))
    };
    let spread = spread.clamp(0.4, 30.0);
    let whole = (2.0 * spread + 1.0) / (2.0 * PI) / (1.0 + 0.9 * spread.sqrt());
    let turn = (way - wind.turn).rem_euclid(TAU);
    let toward = ((turn * 0.5).cos().abs()).powf(2.0 * spread) * whole;
    let speed = (pace(k * 1.01, wind.depth) - w) / (k * 0.01);
    s * shallow * toward * speed / k
}

impl Square {
    fn add_up(&mut self, time: f32) {
        // Three real pictures need one and a half transforms: two in the first, one in the second.
        let mut a = vec![[0.0f32; 2]; SIDE * SIDE];
        let mut b = vec![[0.0f32; 2]; SIDE * SIDE];
        let step = TAU / self.size;
        for j in 0..SIDE {
            for i in 0..SIDE {
                let at = j * SIDE + i;
                let other = (SIDE - j) % SIDE * SIDE + (SIDE - i) % SIDE;
                let (p, q) = (self.start[at], self.start[other]);
                if p == [0.0; 2] && q == [0.0; 2] {
                    continue;
                }
                let (s, c) = (self.turn[at] * time).sin_cos();
                let (s2, c2) = (self.turn[other] * time).sin_cos();
                // exp(-i w t) makes the waves run along their k.
                let x = p[0] * c + p[1] * s + q[0] * c2 + q[1] * s2;
                let y = p[1] * c - p[0] * s - (q[1] * c2 - q[0] * s2);
                let (kx, kz) = (wave(i) * step, wave(j) * step);
                let k = (kx * kx + kz * kz).sqrt().max(1e-6);
                // i times the unit k times the height.
                let (dx, dz) = ([-y * kx / k, x * kx / k], [-y * kz / k, x * kz / k]);
                a[at] = [x - dx[1], y + dx[0]];
                b[at] = dz;
            }
        }
        both_ways(&mut a);
        both_ways(&mut b);
        for at in 0..SIDE * SIDE {
            self.made[0][at] = a[at][0];
            self.made[1][at] = a[at][1];
            self.made[2][at] = b[at][0];
        }
    }
}

/// The fast Fourier transform of a square, with e to the plus.
fn both_ways(g: &mut [[f32; 2]]) {
    let table: Vec<[f32; 2]> = (0..SIDE / 2)
        .map(|i| {
            let (s, c) = (TAU * i as f32 / SIDE as f32).sin_cos();
            [c, s]
        })
        .collect();
    g.chunks_exact_mut(SIDE).for_each(|r| transform(r, &table));
    let mut column = [[0.0f32; 2]; SIDE];
    for i in 0..SIDE {
        for j in 0..SIDE {
            column[j] = g[j * SIDE + i];
        }
        transform(&mut column, &table);
        for j in 0..SIDE {
            g[j * SIDE + i] = column[j];
        }
    }
}

fn transform(r: &mut [[f32; 2]], table: &[[f32; 2]]) {
    let n = r.len();
    let bits = n.ilog2();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            r.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        for block in r.chunks_exact_mut(half * 2) {
            let (low, high) = block.split_at_mut(half);
            for (k, (a, b)) in low.iter_mut().zip(high).enumerate() {
                let t = table[k * (n / 2 / half)];
                let m = [b[0] * t[0] - b[1] * t[1], b[0] * t[1] + b[1] * t[0]];
                *b = [a[0] - m[0], a[1] - m[1]];
                *a = [a[0] + m[0], a[1] + m[1]];
            }
        }
        half *= 2;
    }
}

/// From where the meshes are seen, so that they are finer up close: a fan around `x` and `z`.
#[derive(Clone, Copy, Debug)]
pub struct Fan {
    pub x: f32,
    pub z: f32,
    /// Its middle, in radians: 0 looks along z to the land, PI out to sea. And half its angle.
    pub way: f32,
    pub half: f32,
    pub near: f32,
    pub far: f32,
    /// Steps to the side and into the distance.
    pub cells: (u32, u32),
}

impl Fan {
    fn place(&self, i: u32, j: u32) -> (f32, f32, f32) {
        let a = self.way + mix(-self.half, self.half, i as f32 / self.cells.0 as f32);
        let r = self.near * (self.far / self.near).powf(j as f32 / self.cells.1 as f32);
        (self.x + a.sin() * r, self.z + a.cos() * r, r)
    }

    fn mesh(&self, look: impl Fn(f32, f32, f32) -> (V3, V3, f32) + Sync, keep: f32) -> Mesh {
        let (w, h) = (
            self.cells.0.max(1) as usize + 1,
            self.cells.1.max(1) as usize + 1,
        );
        let mut flat = vec![0.0f32; w * h * 7];
        rows([&mut flat], w * 7, |j, [row]| {
            for (i, out) in row.chunks_exact_mut(7).enumerate() {
                let (x, z, r) = self.place(i as u32, j as u32);
                let (p, c, k) = look(x, z, r);
                out.copy_from_slice(&[p.x, p.y, p.z, c.x, c.y, c.z, k]);
            }
        });
        let mut m = Mesh::default();
        for q in flat.chunks_exact(7) {
            m.at.push(v3(q[0], q[1], q[2]));
            m.color.push(v3(q[3], q[4], q[5]));
        }
        let kept = |i: usize| flat[i * 7 + 6];
        for j in 0..h - 1 {
            for i in 0..w - 1 {
                let a = j * w + i;
                let four = [a, a + 1, a + w, a + w + 1];
                if four.iter().map(|c| kept(*c)).fold(f32::MIN, f32::max) <= keep {
                    continue;
                }
                let [a, b, c, d] = four.map(|c| c as u32);
                m.triangles.push([a, c, b]);
                m.triangles.push([b, c, d]);
            }
        }
        m.smooth();
        // Only the part above `keep` stays, cut through the triangles at its edge. Corners that no
        // triangle uses cost room in the card.
        let mut names = vec![u32::MAX; m.at.len()];
        let mut cuts: HashMap<(u32, u32), u32> = HashMap::new();
        let mut small = Mesh::default();
        for t in &m.triangles {
            let (mut shape, mut count) = ([0u32; 4], 0);
            for k in 0..3 {
                let (one, two) = (t[k], t[(k + 1) % 3]);
                let (c, d) = (kept(one as usize), kept(two as usize));
                if c > keep {
                    let i = one as usize;
                    if names[i] == u32::MAX {
                        names[i] = small.corner(m.at[i], m.normal[i], m.color[i]);
                    }
                    shape[count] = names[i];
                    count += 1;
                }
                if (c > keep) != (d > keep) {
                    let edge = (one.min(two), one.max(two));
                    shape[count] = *cuts.entry(edge).or_insert_with(|| {
                        let (i, j) = (edge.0 as usize, edge.1 as usize);
                        let part = ((keep - kept(i)) / (kept(j) - kept(i))).clamp(0.0, 1.0);
                        small.corner(
                            m.at[i].mix(m.at[j], part),
                            m.normal[i].mix(m.normal[j], part).unit(),
                            m.color[i].mix(m.color[j], part),
                        )
                    });
                    count += 1;
                }
            }
            let [a, b, c, d] = shape;
            if count >= 3 {
                small.triangles.push([a, b, c]);
            }
            if count == 4 {
                small.triangles.push([a, c, d]);
            }
        }
        small
    }
}

/// Shore and sea together, as meshes for a picture.
pub struct Water<'a> {
    pub shore: &'a Shore,
    pub sea: &'a Sea,
}

impl Water<'_> {
    /// The surface of the water at rest at x and z, moved by all waves. `far` is the distance of
    /// the eye.
    pub fn surface(&self, x: f32, z: f32, far: f32) -> V3 {
        let b = &self.shore.beach;
        // Where the grid of the shore ends, its swell runs on out to sea.
        let on = smooth(b.sea + 0.3, b.sea + 3.0, z);
        let mut y = 0.0;
        let mut thin = 0.0;
        if on > 0.0 {
            let sand = self.shore.at(&self.shore.sand, x, z);
            let deep = (self.shore.at(&self.shore.shown, x, z) - sand).max(0.0);
            thin = 1.0 - smooth(0.05, 0.9, deep);
            // Under the sand where it is dry, and a shining film where it just was wet.
            let film = self.shore.at(&self.shore.film, x, z);
            let under = mix(-0.004, 0.0006, smooth(0.35, 0.7, film));
            y = sand
                + if deep > 0.0015 {
                    deep
                } else {
                    mix(under, deep, deep / 0.0015)
                };
        }
        if on < 1.0 {
            let fades = (-(b.sea - z).max(0.0) / 60.0).exp();
            y = mix(self.shore.incoming(x, z, self.shore.time) * fades, y, on);
        }
        let small = 1.0 - smooth(0.86, 1.0, thin);
        let near = mix(0.0, mix(0.55, 1.0, thin), on);
        v3(x, y, z) + self.sea.moved(x, z, far, near) * small
    }

    /// The water, for a surface like [`clear`].
    pub fn mesh(&self, fan: &Fan) -> Mesh {
        let b = self.shore.beach;
        fan.mesh(
            |x, z, r| {
                let wet = if z < b.sea + 0.5 {
                    1.0
                } else if z > b.land {
                    0.0
                } else {
                    self.shore.at(&self.shore.film, x, z)
                };
                (self.surface(x, z, r), V3::ONE, wet)
            },
            0.3,
        )
    }

    /// The foam, a little above the water and lumpy where it rolls, for a surface like [`white`].
    pub fn foam(&self, fan: &Fan) -> Mesh {
        let step = ((fan.far / fan.near).ln() / fan.cells.1 as f32)
            .max(2.0 * fan.half / fan.cells.0 as f32);
        let b = self.shore.beach;
        fan.mesh(
            |x, z, r| {
                if z < b.sea + 0.5 || z > b.land {
                    return (v3(x, -1.0, z), V3::ONE, 0.0);
                }
                let c = self.shore.lace(x, z, r * step);
                let front = self.shore.at(&self.shore.front, x, z) * self.shore.broken(x, z);
                let wild = (self.shore.at(&self.shore.roll, x, z) * 0.15)
                    .max(front)
                    .clamp(0.0, 1.0);
                let sand = self.shore.at(&self.shore.sand, x, z);
                let deep = (self.shore.at(&self.shore.shown, x, z) - sand).max(0.0);
                let p = self.surface(x, z, r);
                let t = self.shore.time;
                // Lumps that boil up and sink again.
                let seen = |size: f32| 1.0 - smooth(0.25, 0.9, r * 0.006 / size);
                let lump = |size: f32, pace: f32| {
                    let q = noise(v3(x / size, p.y / size + t * pace, (z - t * 0.8) / size));
                    // Rounded puffs with creases between them.
                    let puff = (2.0 * q - 1.0).abs();
                    (puff * (2.0 - puff)) * seen(size)
                };
                let boil = if wild > 0.02 {
                    // Lower toward its edge, where it goes under the water.
                    wild * deep.min(0.5)
                        * smooth(0.5, 0.75, c)
                        * (0.13 * lump(0.47, 1.0)
                            + 0.14 * lump(0.19, 1.9)
                            + 0.13 * lump(0.08, 3.0)
                            + 0.09 * lump(0.033, 4.5))
                } else {
                    0.0
                };
                let fine = 0.7 + 0.6 * mix(0.5, noise(v3(x * 90.0, t * 1.5, z * 90.0)), seen(0.03));
                let thick = ((c - 0.5) * 0.012).clamp(-0.003, 0.0035) * fine;
                let shade = mix(0.80, 0.93, smooth(0.5, 0.9, c));
                (
                    // Lumps stand out of a steep front, not only upward.
                    p + V3::UP * thick + v3(0.0, 0.62, 0.78 * front).unit() * boil,
                    v3(shade, shade * 1.005, shade * 1.01),
                    c,
                )
            },
            0.5,
        )
    }

    /// The sand with its wet parts darker, for a rough surface. `dry` is its color,
    /// `height` the ground outside the grid, and `rough` what is added to it where it is dry.
    pub fn sand(
        &self,
        fan: &Fan,
        height: impl Fn(f32, f32) -> f32 + Sync,
        rough: impl Fn(f32, f32) -> f32 + Sync,
        dry: V3,
    ) -> Mesh {
        let b = self.shore.beach;
        fan.mesh(
            |x, z, _| {
                // The same curve as the water has, or the two would cross.
                let on = smooth(b.sea + 0.3, b.sea + 1.0, z)
                    * (1.0 - smooth(b.land - 1.0, b.land - 0.2, z));
                let mut y = if on > 0.0 {
                    self.shore.at(&self.shore.sand, x, z)
                } else {
                    0.0
                };
                if on < 1.0 {
                    y = mix(height(x, z), y, on);
                }
                let damp = match z {
                    z if z > b.land => 0.0,
                    z if z < b.sea => 1.0,
                    _ => self.shore.at(&self.shore.damp, x, z).clamp(0.0, 1.0),
                };
                let damp = smooth(
                    0.0,
                    0.75,
                    damp + 0.2 * (noise(v3(x * 5.0, 1.0, z * 5.0)) - 0.5),
                );
                let y = y + rough(x, z) * (1.0 - smooth(0.0, 0.5, damp));
                let wet = v3(dry.x * 0.40, dry.y * 0.36, dry.z * 0.33);
                let mut c = dry.mix(wet, damp);
                // Far down, the light that the water itself sends back.
                c = c.mix(v3(0.03, 0.17, 0.19), smooth(0.35, 1.5, -y));
                (v3(x, y, z), c, 1.0)
            },
            0.0,
        )
    }
}

/// Sea water near sand.
pub fn clear() -> Surface {
    Surface {
        kind: Kind::Clear,
        rough: 0.09,
        deep: v3(1.15, 0.24, 0.27),
        ..Surface::default()
    }
}

/// Foam.
pub fn white() -> Surface {
    Surface {
        rough: 0.75,
        through: 0.4,
        deep: v3(0.9, 1.0, 1.0),
        bump: 0.35,
        bump_size: 0.006,
        shine: 0.6,
        ..Surface::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slope(x: f32, z: f32) -> f32 {
        z * 0.1 + 0.05 * (x / 6.0 * TAU).sin()
    }

    fn small(swell: f32) -> Shore {
        let cells = (64, 96);
        Shore::new(
            Beach {
                wide: 6.0,
                sea: -6.0,
                land: 3.0,
                cells,
                swell,
                ..Beach::default()
            },
            slope,
        )
    }

    #[test]
    fn still_water_stays_still() {
        let mut s = small(0.0);
        let before = s.depth.clone();
        s.go_on(3.0);
        for (a, b) in s.depth.iter().zip(&before) {
            assert!((a - b).abs() < 2e-3, "{a} {b}");
        }
        assert!(
            s.inward
                .iter()
                .zip(&s.depth)
                .all(|(v, d)| *d < 0.01 || v.abs() < 0.02)
        );
        assert!(s.foam.iter().all(|f| *f < 0.02));
    }

    #[test]
    fn waves_run_up_and_leave_foam_and_wet_sand() {
        let mut s = small(0.3);
        s.go_on(12.0);
        let all = [
            &s.depth, &s.along, &s.inward, &s.foam, &s.roll, &s.damp, &s.film, &s.shown,
        ];
        assert!(all.iter().all(|g| g.iter().all(|v| v.is_finite())));
        assert!(s.depth.iter().all(|d| (0.0..3.0).contains(d)));
        assert!(s.foam.iter().any(|f| *f > 0.3));
        // Sand above still water got wet.
        assert!(
            s.damp
                .iter()
                .zip(&s.sand)
                .any(|(d, b)| *b > 0.08 && *d > 0.5)
        );
        let w = Water {
            shore: &s,
            sea: &Sea::new(Wind::default()),
        };
        let fan = Fan {
            x: 3.0,
            z: 4.0,
            way: PI,
            half: 0.5,
            near: 0.5,
            far: 300.0,
            cells: (80, 80),
        };
        for m in [
            w.mesh(&fan),
            w.foam(&fan),
            w.sand(&fan, slope, |_, _| 0.0, V3::ONE),
        ] {
            assert!(!m.triangles.is_empty());
            assert!(m.at.iter().all(|p| p.is_finite()));
        }
        // Seen from above, the water's triangles face up.
        assert!(w.mesh(&fan).normal.iter().filter(|n| n.y < 0.0).count() < 100);
    }

    #[test]
    fn the_sea_is_as_high_as_its_spectrum_says() {
        let wind = Wind {
            depth: 200.0,
            chop: 0.0,
            ..Wind::default()
        };
        let mut sea = Sea::new(wind);
        sea.at_time(3.0);
        let n = 200;
        let sum: f32 = (0..n * n)
            .map(|k| {
                sea.moved((k % n) as f32 * 0.97, (k / n) as f32 * 0.97, 0.0, 0.0)
                    .y
                    .powi(2)
            })
            .sum();
        let high = 4.0 * (sum / (n * n) as f32).sqrt();
        // JONSWAP: 0.0016 times the root of the fetch without units.
        let told = 0.0016 * (G * wind.reach / wind.speed.powi(2)).sqrt() * wind.speed.powi(2) / G;
        assert!(high > told * 0.6 && high < told * 1.5, "{high} {told}");
    }

    #[test]
    fn a_wave_turns_into_its_own_transform() {
        let mut g = vec![[0.0f32; 2]; SIDE * SIDE];
        g[3] = [1.0, 0.0];
        both_ways(&mut g);
        for i in 0..SIDE {
            let (s, c) = (TAU * 3.0 * i as f32 / SIDE as f32).sin_cos();
            assert!((g[i][0] - c).abs() < 1e-4 && (g[i][1] - s).abs() < 1e-4);
        }
    }
}
