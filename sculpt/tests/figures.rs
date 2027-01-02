use sanderling_sculpt::{
    Act, CHARACTERS, COMMON_MOVES, Easel, MOVES, Pose, SANDERLING, Scene, Sculpture, StrandKind,
};

fn bird(moves: &str) -> Sculpture {
    Sculpture::new(Scene::parse(&format!("{SANDERLING}{moves}")).unwrap(), 40)
}

fn picture(figure: &Sculpture, size: usize, pose: &Pose) -> Vec<u8> {
    let mut pixels = vec![7; size * size * 4];
    figure.draw(&mut Easel::default(), &mut pixels, size, size, pose);
    pixels
}

#[test]
fn every_act_of_every_character_can_be_seen() {
    for (name, own) in CHARACTERS {
        let figure = bird(&format!("{COMMON_MOVES}{own}"));
        for act in Act::ALL {
            for time in [0.0, 1.3, 77.7, 100_000.0] {
                let pixels = picture(&figure, 64, &Pose::doing(act, time));
                let seen = pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
                assert!(seen > 400, "{name} {act:?} {time}: {seen}");
                // Premultiplied: no color is brighter than its alpha.
                assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3].saturating_add(1))));
            }
        }
    }
}

#[test]
fn pictures_do_not_depend_on_threads_or_earlier_pictures() {
    let figure = bird(MOVES);
    let pose = Pose::doing(Act::Run, 0.4);
    let mut easel = Easel::default();
    let mut first = vec![0; 300 * 300 * 4];
    figure.draw(&mut easel, &mut first, 300, 300, &pose);
    let mut small = vec![0; 20 * 50 * 4];
    figure.draw(&mut easel, &mut small, 20, 50, &Pose::doing(Act::Cheer, 9.0));
    let mut again = vec![0; 300 * 300 * 4];
    figure.draw(&mut easel, &mut again, 300, 300, &pose);
    assert!(first == again);
}

/// The lowest points of the left and right foot, which are the only things near the ground.
fn soles(figure: &Sculpture, pose: &Pose) -> [f32; 2] {
    let posed = figure.posed(pose);
    [1.0, -1.0].map(|side| {
        posed.points.iter().filter(|p| p.at.x * side > 0.0).map(|p| p.at.y).fold(9.0, f32::min)
    })
}

#[test]
fn feet_stay_on_the_ground_while_the_body_moves() {
    let figure = bird(MOVES);
    for act in [Act::Rest, Act::Look, Act::Nudge, Act::Nap] {
        for i in 0..40 {
            for sole in soles(&figure, &Pose::doing(act, i as f32 * 0.21)) {
                assert!(sole.abs() < 0.035, "{act:?} at {i}: {sole}");
            }
        }
    }
    // One leg is tucked away in sleep.
    let [left, right] = soles(&figure, &Pose::doing(Act::Roost, 1.0));
    assert!(left.abs() < 0.03 && right > 0.12, "{left} {right}");
}

#[test]
fn legs_are_never_torn() {
    // The foot, the shin and the thigh are parts of their own. In any pose, no piece of a leg
    // may be far from all others: that is how the first bird looked while it ran.
    let figure = bird(MOVES);
    for act in Act::ALL {
        for i in 0..24 {
            let posed = figure.posed(&Pose::doing(act, i as f32 * 0.073));
            let mut heights: Vec<f32> =
                posed.points.iter().filter(|p| p.at.x > 0.0).map(|p| p.at.y).collect();
            heights.sort_by(f32::total_cmp);
            let gap = heights.windows(2).map(|w| w[1] - w[0]).fold(0.0, f32::max);
            assert!(gap < 0.05, "{act:?} at {i}: {gap}");
        }
    }
}

#[test]
fn a_renderer_gets_feathers_and_surface_apart() {
    let figure = bird(MOVES);
    let posed = figure.posed(&Pose::default());
    let count = |kind| posed.strands.iter().filter(|s| s.kind == kind).count();
    assert!(count(StrandKind::Down) > 300);
    assert!(count(StrandKind::Feather) > 100);
    assert!(count(StrandKind::Quill) > 20);
    assert!(posed.triangles.iter().flatten().all(|c| (*c as usize) < posed.points.len()));
    for s in &posed.strands {
        assert!(s.wide > 0.0 && (s.tip - s.root).length() < 0.6, "{s:?}");
    }
}

#[test]
fn bad_texts_are_refused_with_their_line() {
    for (text, line, what) in [
        ("part a\nball 0 0 0 size 1 color red", 2, "no color red"),
        ("color a #ffffff\npart a\nball 0 0 nan size 1 color a", 3, "the place"),
        ("color a #ffffff\npart a\nball 0 0 0 size 1e9 color a", 3, "the size"),
        ("part a on a", 1, "no part a"),
        ("part a\nmove keys turn-x every 2 1 0 .5 0", 2, "the time of a key"),
        ("part a\nmove keys turn-x every 2", 2, "the keys are missing"),
        ("part a\npart b\npart c on b\nleg a b c", 4, "b must be on a"),
        ("color a #ffffff\npart a\neye 0 0 0 size .1 out 0 1 0 color a lid a", 3, "straight up"),
        ("", 0, "nothing to see"),
    ] {
        let error = Scene::parse(text).unwrap_err();
        assert!(error.line == line && error.what.contains(what), "{text}: {error}");
    }
    assert!(Scene::parse(&"#\n".repeat(20_000)).is_err());
}

/// A model may write anything. Whatever can be read must also be made and drawn, in little time.
#[test]
fn garbled_texts_do_no_harm() {
    let text = format!("{SANDERLING}{MOVES}");
    let lines: Vec<&str> = text.lines().collect();
    let mut seed = 5u32;
    let mut luck = |n: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % n
    };
    let odd = ["0", "-20", "20", ".002", "360", "1e-30", "-0", "0.5", "mirror", "loose"];
    let mut drawn = 0;
    for _ in 0..60 {
        let mut text = String::new();
        for line in &lines {
            if luck(30) == 0 {
                continue;
            }
            let mut words: Vec<&str> = line.split(' ').collect();
            if luck(12) == 0 {
                let at = luck(words.len());
                words[at] = odd[luck(odd.len())];
            }
            text += &words.join(" ");
            text += "\n";
        }
        let Some((text, _)) = sanderling_sculpt::mend(&text) else { continue };
        let figure = Sculpture::new(Scene::parse(&text).unwrap(), 16);
        for act in [Act::Rest, Act::Run] {
            picture(&figure, 32, &Pose::doing(act, 3.3));
        }
        drawn += 1;
    }
    assert!(drawn > 30, "{drawn}");
}

/// Every material, a skin between three places, and eyes of their own.
#[test]
fn figures_of_all_materials_can_be_seen() {
    let mut text = String::from("part a at 0 0 0\n");
    let names =
        ["plain", "skin", "cloth", "horn", "metal", "glass", "glow", "scale", "leather", "wood", "stone", "paint"];
    for (i, name) in names.iter().enumerate() {
        let (x, z) = ((i % 4) as f32 * 0.3, (i / 4) as f32 * 0.5);
        text = format!("color {name} #8a6a50 gloss .5 surface {name}\n{text}");
        text += &format!("  ball {x} .2 {z} size .12 color {name}\n");
        text += &format!("  web {x} .3 {z} to {x} .6 {z} to {} .5 {z} size .02 color {name}\n", x + 0.1);
    }
    let other = [include_str!("../scenes/robot-owl.txt"), include_str!("../scenes/dragon.txt")];
    for text in other.into_iter().chain([&text[..]]) {
        let figure = Sculpture::new(Scene::parse(text).unwrap(), 40);
        let mut pixels = vec![0; 96 * 96 * 4];
        for act in Act::ALL {
            figure.draw(&mut Easel::default(), &mut pixels, 96, 96, &Pose::doing(act, 1.7));
            let seen = pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            assert!(seen > 400, "{act:?}: {seen}");
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3].saturating_add(1))));
        }
    }
    for bad in ["web 0 0 0 to 1 0 0 size .1", "web 0 0 0 to 1 0 0 to 2 0 0 size .1"] {
        let text = format!("color c #ffffff\npart a at 0 0 0\n  {bad} color c");
        assert_eq!(Scene::parse(&text).unwrap_err().line, 3);
    }
}

/// Limbs with flat ends, and cuts like a box.
#[test]
fn flat_and_square_shapes() {
    let figure = |more: &str| {
        let text = format!("color c #ffffff\npart a at 0 0 0\n  limb 0 0 0 to 0 1 0 size .2 flat color c\n{more}");
        Sculpture::new(Scene::parse(&text).unwrap(), 60).posed(&Pose::default())
    };
    let highest = |p: sanderling_sculpt::Posed| p.points.iter().map(|p| p.at.y).fold(0.0, f32::max);
    assert!((highest(figure("")) - 1.0).abs() < 0.02);
    assert!((highest(figure("  cut 0 1 0 size 1 .5 1 square")) - 0.5).abs() < 0.03);
    let bad = "color c #ffffff\npart a at 0 0 0\n  limb 0 0 0 to 0 0 0 size .2 flat color c";
    assert_eq!(Scene::parse(bad).unwrap_err().line, 3);
}

#[test]
fn things_can_be_read() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/scenes/things");
    let mut count = 0;
    for file in std::fs::read_dir(folder).unwrap() {
        let path = file.unwrap().path();
        if let Err(error) = Scene::parse(&std::fs::read_to_string(&path).unwrap()) {
            panic!("{}: {error}", path.display());
        }
        count += 1;
    }
    assert_eq!(count, 13);
}
