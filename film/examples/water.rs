//! Waves on a beach. `cargo run --release --example water OUT FROM TO PER_SECOND SAMPLES [WIDTH]`
//! writes OUT-0001.png and so on, for the seconds FROM to TO.
use sanderling_film::water::*;
use sanderling_film::*;
use std::time::{Duration, Instant};

const WIDE: f32 = 24.0;

fn ground(x: f32, z: f32) -> f32 {
    let t = x / WIDE * std::f32::consts::TAU;
    // A beach that is steeper at the water's edge, with soft cusps and a bar further out.
    let slope = if z > 0.0 {
        z * 0.115 - z * z * 0.0035
    } else {
        z * 0.082
    };
    let bar = 0.13 * (-(z + 8.5) * (z + 8.5) / 5.0).exp();
    let cusps = 0.035 * (t * 2.0 + 0.6).sin() * (-(z - 0.5) * (z - 0.5) / 14.0).exp()
        + 0.03 * (t * 3.0 + z * 0.3).cos() * (-(z + 7.0) * (z + 7.0) / 20.0).exp();
    (slope + bar + cusps).max(-4.0)
}

fn rough(x: f32, z: f32) -> f32 {
    let dry = smooth(1.5, 4.5, z);
    let p = v3(x, 0.0, z);
    (hills(p * 1.3, 4) - 0.35) * 0.08 * dry + (hills(p * 24.0, 3) - 0.3) * 0.007
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let num = |i: usize, or: f32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let (from, to, rate, looks) = (
        num(2, 20.0),
        num(3, 20.0),
        num(4, 24.0),
        num(5, 16.0) as u32,
    );
    let (width, height) = (num(6, 640.0) as u32, num(6, 640.0) as u32 * 9 / 16);
    let mut shore = Shore::new(
        Beach {
            wide: WIDE,
            land: 8.0,
            swell: 0.28,
            ..Beach::default()
        },
        ground,
    );
    let mut sea = Sea::new(Wind::default());
    let t = Instant::now();
    shore.go_on(from);
    println!(
        "{from} s of water in {:?}, {} steps",
        t.elapsed(),
        shore.steps
    );
    if rate <= 0.0 {
        return maps(&shore, &args[1]);
    }
    let studio = Studio::new().unwrap();
    // More would not fit into the 128 MB that software drawing takes at once.
    let fine = width.min(660);
    let count = ((to - from) * rate).round() as u32 + 1;
    for n in 0..count {
        let t = Instant::now();
        if n > 0 {
            shore.go_on(1.0 / rate);
        }
        let water_took = t.elapsed();
        sea.at_time(shore.time);
        let eye = v3(9.0, 0.85, 3.9);
        let look = v3(5.4, 0.0, -0.6);
        let way = (look - eye).x.atan2((look - eye).z);
        let fan = Fan {
            x: eye.x,
            z: eye.z,
            way,
            half: 0.62,
            near: 0.8,
            far: 1500.0,
            cells: (fine, fine * 17 / 16),
        };
        let under = Fan {
            far: 40.0,
            cells: (fine, fine * 3 / 4),
            ..fan
        };
        let w = Water {
            shore: &shore,
            sea: &sea,
        };
        let mut s = Scene::default();
        let sand = s.surface(Surface {
            rough: 0.85,
            shine: 0.5,
            bump: 0.35,
            bump_size: 0.004,
            mottle: 0.12,
            ..Default::default()
        });
        let (clear, white) = (s.surface(clear()), s.surface(white()));
        for (m, k) in [
            (w.sand(&under, ground, rough, v3(0.62, 0.50, 0.37)), sand),
            (w.mesh(&fan), clear),
            (w.foam(&fan), white),
        ] {
            let m = s.mesh(m);
            s.add(Thing::new(m).surface(k));
        }
        s.sky = Sky {
            sun: v3(-0.90, 0.33, -0.36).unit(),
            sun_color: v3(4.6, 3.3, 2.1),
            sun_spread: 0.025,
            high: v3(0.20, 0.34, 0.62),
            low: v3(0.85, 0.68, 0.55),
            ground: v3(0.2, 0.25, 0.28),
            glow: 0.45,
            clouds: 0.45,
            cloud: v3(1.0, 0.86, 0.78),
            cloud_seed: 3.0,
            stars: 0.0,
        };
        s.mist = Mist {
            dense: 0.0006,
            color: v3(1.0, 0.95, 0.9),
            fall: 0.02,
            base: 0.0,
            ahead: 0.6,
        };
        s.camera = Camera {
            eye,
            look_at: look,
            lens: 30.0,
            focus: 4.0,
            stop: 8.0,
            ..s.camera
        };
        s.grade = Grade {
            exposure: -0.35,
            contrast: 1.18,
            color: 1.1,
            ..s.grade
        };
        let built = t.elapsed();
        let mut take = studio.start(&s, width, height).unwrap();
        while take.samples() < looks {
            take.portion(Duration::from_millis(400)).unwrap();
        }
        let p = take.picture(0.7).unwrap();
        println!(
            "{n}: water {water_took:?}, meshes {built:?}, all {:?}",
            t.elapsed()
        );
        save(&format!("{}-{:04}.png", args[1], n), &p);
    }
}

fn save(to: &str, p: &Picture) {
    let file = std::io::BufWriter::new(std::fs::File::create(to).unwrap());
    let mut e = png::Encoder::new(file, p.width, p.height);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()
        .unwrap()
        .write_image_data(&p.pixels)
        .unwrap();
}

/// Height above still water, depth, inward speed, foam and lace from above, side by side, and
/// one cut through the shore as text.
fn maps(s: &Shore, to: &str) {
    let (w, h) = s.beach.cells;
    let (n, m) = (5usize, 1usize);
    let mut p = vec![255u8; w * n * h * m * 4];
    for j in 0..h {
        for i in 0..w {
            let at = j * w + i;
            let x = (i as f32 + 0.5) / w as f32 * s.beach.wide;
            let z = s.beach.sea + (j as f32 + 0.5) / h as f32 * (s.beach.land - s.beach.sea);
            let wet = s.depth[at] > 1e-3;
            let up = if wet {
                s.sand[at] + s.depth[at] + 0.4
            } else {
                0.0
            };
            for (k, v) in [
                up,
                s.depth[at] * 2.0,
                s.inward[at] * 0.2 + 0.5,
                s.foam[at],
                s.lace(x, z, 0.01),
            ]
            .into_iter()
            .enumerate()
            {
                let at = (j * w * n + k * w + i) * 4;
                p[at..at + 3].fill((v.clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
    }
    for j in (0..h).step_by(8) {
        let at = j * w + w / 3;
        println!(
            "{j} sand {:.3} top {:.3} depth {:.4} in {:.2} roll {:.2}",
            s.sand[at],
            s.sand[at] + s.depth[at],
            s.depth[at],
            s.inward[at],
            s.roll[at]
        );
    }
    let (width, height) = ((w * n) as u32, (h * m) as u32);
    save(
        to,
        &Picture {
            width,
            height,
            pixels: p,
            depth: Vec::new(),
            samples: 1,
        },
    );
}
