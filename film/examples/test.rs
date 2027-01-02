//! Balls of each surface in a small studio. `cargo run --release --example test OUT SECONDS`
use sanderling_film::*;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut s = Scene::default();
    let b = s.mesh(make::ball(40));
    let land = s.mesh(make::land((-6.0, -6.0), (6.0, 6.0), (100, 100), |x, z| {
        (
            0.02 * hills(v3(x * 2.0, 0.0, z * 2.0), 3),
            v3(0.5, 0.42, 0.33),
        )
    }));
    s.add(Thing::new(land));
    let kinds = [
        Surface {
            color: v3(0.8, 0.25, 0.15),
            rough: 0.5,
            ..Default::default()
        },
        Surface {
            color: v3(0.9, 0.55, 0.35),
            kind: Kind::Wax,
            deep: v3(0.12, 0.04, 0.02),
            rough: 0.4,
            ..Default::default()
        },
        Surface {
            color: v3(0.95, 0.7, 0.35),
            metal: 1.0,
            rough: 0.25,
            ..Default::default()
        },
        Surface {
            kind: Kind::Clear,
            deep: v3(0.8, 0.2, 0.3),
            ..Default::default()
        },
        Surface {
            color: v3(0.05, 0.1, 0.4),
            coat: 1.0,
            rough: 0.6,
            ..Default::default()
        },
    ];
    for (i, k) in kinds.into_iter().enumerate() {
        let k = s.surface(k);
        let x = i as f32 * 1.1 - 2.2;
        s.add(
            Thing::new(b)
                .size(0.5)
                .at(v3(x, 0.5, 0.3 * (i as f32 - 2.0).abs()))
                .surface(k),
        );
    }
    s.camera = Camera {
        eye: v3(0.0, 1.3, 5.0),
        look_at: v3(0.0, 0.45, 0.0),
        lens: 45.0,
        focus: 4.9,
        stop: 2.0,
        ..s.camera
    };
    s.sky.clouds = 0.4;
    let t = std::time::Instant::now();
    let studio = Studio::new().unwrap();
    println!("{} ready after {:?}", studio.card, t.elapsed());
    let mut take = studio.start(&s, 640, 360).unwrap();
    let time = std::time::Duration::from_secs_f32(args[2].parse().unwrap());
    while t.elapsed() < time {
        take.work(
            std::time::Duration::from_secs(1),
            std::time::Duration::from_millis(200),
        )
        .unwrap();
    }
    let p = take.picture(0.6).unwrap();
    println!("{} samples, {:?}", p.samples, t.elapsed());
    save(&args[1], &p);
}
fn save(to: &str, p: &Picture) {
    let mut e = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(to).unwrap()),
        p.width,
        p.height,
    );
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()
        .unwrap()
        .write_image_data(&p.pixels)
        .unwrap();
}
