//! Needs a graphics card, or `mesa-vulkan-drivers`.
use sanderling_film::*;
use std::time::Duration;

fn shot(studio: &Studio, scene: &Scene, looks: u32) -> Picture {
    let mut take = studio.start(scene, 64, 48).unwrap();
    while take.samples() < looks {
        take.portion(Duration::from_millis(50)).unwrap();
    }
    assert!(take.cost().card_time > Duration::ZERO && take.cost().card_bytes > 64 * 48 * 64);
    take.picture(0.5).unwrap()
}

fn level(p: &Picture, x: u32, y: u32) -> u32 {
    let at = ((y * p.width + x) * 4) as usize;
    p.pixels[at..at + 3].iter().map(|c| *c as u32).sum()
}

/// A ball on the ground, with the sun from the right.
fn ball() -> Scene {
    let mut s = Scene::default();
    let ground = s.mesh(make::land((-9.0, -9.0), (9.0, 9.0), (4, 4), |_, _| {
        (0.0, V3::ONE * 0.5)
    }));
    let ball = s.mesh(make::ball(24));
    s.add(Thing::new(ground));
    s.add(
        Thing::new(ball)
            .size(0.5)
            .at(v3(0.0, 0.5, 0.0))
            .tint(V3::ONE * 0.6),
    );
    s.sky.sun = v3(1.0, 0.7, 0.2);
    s.camera = Camera {
        eye: v3(0.0, 1.5, 4.0),
        look_at: v3(0.0, 0.4, 0.0),
        lens: 40.0,
        stop: 16.0,
        ..s.camera
    };
    s.grade.vignette = 0.0;
    s
}

#[test]
fn light_shadow_and_depth() {
    let studio = Studio::new().unwrap();
    let p = shot(&studio, &ball(), 24);
    assert_eq!((p.pixels.len(), p.depth.len()), (64 * 48 * 4, 64 * 48));
    // The side toward the sun is brighter, and the shadow falls to the other side.
    let (lit, dark) = (level(&p, 36, 22), level(&p, 27, 24));
    assert!(lit > dark + 60, "{lit} {dark}");
    let (lit, dark) = (level(&p, 50, 30), level(&p, 21, 29));
    assert!(lit > dark + 60, "{lit} {dark}");
    // Metres to the ball, and nothing but sky at the top.
    let middle = p.depth[24 * 64 + 32];
    assert!((3.3..4.2).contains(&middle), "{middle}");
    assert!(p.depth[32] > 1000.0);

    // Strange numbers must neither end the program nor spread over the picture.
    let mut odd = ball();
    odd.things[1].tint = V3::ONE * f32::NAN;
    odd.add(Thing::new(1).size(0.0));
    odd.add(Thing::new(1).at(v3(f32::INFINITY, 0.0, 0.0)));
    shot(&studio, &odd, 2);

    let mut night = ball();
    night.sky.sun_color = V3::ZERO;
    (night.sky.high, night.sky.low, night.sky.ground) = (V3::ZERO, V3::ZERO, V3::ZERO);
    assert!(level(&shot(&studio, &night, 2), 36, 22) < 12);

    let changes: [(&str, fn(&mut Scene)); 5] = [
        ("surface", |s| s.things[0].surface = Some(99)),
        ("mesh", |s| s.things[0].mesh = 99),
        ("corner", |s| s.meshes[0].triangles.push([0, 1, 9999])),
        ("normal", |s| s.meshes[0].normal.clear()),
        ("nowhere", |s| s.meshes[0].at[0].x = f32::NAN),
    ];
    for (what, change) in changes {
        let mut bad = ball();
        change(&mut bad);
        assert!(studio.start(&bad, 64, 48).is_err(), "{what}");
    }
    assert!(studio.start(&ball(), 64, 1 << 20).is_err());
    assert!(studio.start(&Scene::default(), 64, 48).is_ok());
}

#[test]
fn a_larger_picture_of_the_same() {
    let studio = Studio::new().unwrap();
    let scene = ball();
    let aim = Duration::from_millis(50);
    let mut small = studio.start(&scene, 64, 48).unwrap();
    small.portion(aim).unwrap();
    let card_bytes = small.cost().card_bytes;
    let mut large = small.resized(128, 96).unwrap();
    assert_eq!(large.samples(), 0);
    assert!(large.cost().card_bytes > card_bytes);
    while large.samples() < 8 {
        large.portion(aim).unwrap();
    }
    let p = large.picture(0.0).unwrap();
    let mut other = studio.start(&scene, 128, 96).unwrap();
    while other.samples() < 8 {
        other.portion(aim).unwrap();
    }
    assert!(p.pixels == other.picture(0.0).unwrap().pixels);
    assert!(large.resized(8, 8).is_err());
}
