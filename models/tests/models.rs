use sanderling_models::{asking, build, figure, find, get};
use serde_json::{Value, json};

const IDS: [&str; 3] = ["rocket-engine", "water-molecule", "animal-cell"];

fn with(shape: &str) -> String {
    format!(
        r##"{{"title": "a", "parts": [{{"name": "b", "color": "#ffffff", "shapes": [{shape}]}}]}}"##
    )
}

#[test]
fn library_is_complete() {
    for id in IDS {
        let built = build(get(id).unwrap().description).unwrap();
        // Quick to send and to draw.
        assert!(built.vertex_count() < 150_000, "{id}");
        let bytes = built.to_bytes();
        let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let (json, vertices) = (number(0), number(4));
        let about: serde_json::Value = serde_json::from_slice(&bytes[8..8 + json]).unwrap();
        let start = 8 + json;
        for at in (start..start + vertices * 24).step_by(4) {
            let number = f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            assert!(number.abs() < 1.0001, "{id}: {number}");
        }
        let corners = (bytes.len() - start - vertices * 24) / 4;
        let parts = about["parts"].as_array().unwrap();
        let counted: u64 = parts
            .iter()
            .map(|part| part["count"].as_u64().unwrap())
            .sum();
        assert_eq!(counted as usize, corners);
        for at in (start + vertices * 24..bytes.len()).step_by(4) {
            assert!(number(at) < vertices);
        }
        assert!(!about["simplified"].as_str().unwrap().is_empty());
        assert!(
            parts
                .iter()
                .all(|part| !part["note"].as_str().unwrap().is_empty())
        );
    }
}

#[test]
fn finds_what_is_meant() {
    let id = |words: &str| find(words).map(|entry| entry.id);
    assert_eq!(id("rocket engine"), Some("rocket-engine"));
    assert_eq!(id(" Rocket\n Engines."), Some("rocket-engine"));
    assert_eq!(id("liquid-propellant rocket"), Some("rocket-engine"));
    assert_eq!(id("H₂O"), Some("water-molecule"));
    assert_eq!(id("Water"), Some("water-molecule"));
    assert_eq!(id("a water molecule"), Some("water-molecule"));
    assert_eq!(id("animal cells"), Some("animal-cell"));
    for other in [
        "",
        "…",
        "water bottle",
        "cell phone",
        "engine",
        "rocket engineer",
        "drink a glass of water",
    ] {
        assert_eq!(id(other), None, "{other}");
    }
    assert_eq!(id(&"rocket engine ".repeat(10)), None);
}

#[test]
fn all_shapes() {
    for shape in [
        r#"{"shape": "ball", "radius": 1, "wall": 0.1, "cut": 90}"#,
        r#"{"shape": "ball", "size": [1, 2, 3]}"#,
        r#"{"shape": "box", "size": [1, 2, 3]}"#,
        r#"{"shape": "box", "size": [1, 2, 3], "round": 9}"#,
        r#"{"shape": "rod", "from": [0, 0, 0], "to": [0, 1, 0], "radius": 0.1, "end_radius": 0.2}"#,
        r#"{"shape": "tube", "points": [[0, 0, 0], [1, 0, 0], [1, 1, 0]], "radius": 0.1, "closed": true}"#,
        r#"{"shape": "ring", "radius": 1, "thickness": 0.1}"#,
        r#"{"shape": "coil", "radius": 1, "thickness": 0.1, "height": 2, "turns": 5}"#,
        r#"{"shape": "turned", "profile": [[0, 1], [1, 0], [0, -1]], "curved": true}"#,
        r#"{"shape": "flat", "outline": [[0, 0], [2, 0], [2, 2], [1, 0.5], [0, 2]], "depth": 0.1}"#,
        r#"{"shape": "ball", "radius": 1, "copies": {"count": 9, "scatter": [5, 5, 5]}}"#,
    ] {
        build(&with(shape)).unwrap_or_else(|error| panic!("{shape}: {error}"));
    }
}

#[test]
fn refuses_what_is_wrong() {
    let many = r#"{"shape": "ball", "radius": 1, "copies": {"count": 400}}, "#.repeat(399);
    let long = format!(
        r#"{{"shape": "tube", "radius": 1, "points": [{}[0, 1, 0]]}}"#,
        "[0, 0, 0], ".repeat(200)
    );
    for shape in [
        r#"{"shape": "ball"}"#,
        r#"{"shape": "ball", "radius": -1}"#,
        r#"{"shape": "ball", "radius": 1e39}"#,
        r#"{"shape": "ball", "radius": 1, "at": [0, 1e30, 0]}"#,
        r#"{"shape": "ball", "radius": 1, "cut": 360}"#,
        r#"{"shape": "ball", "radius": 1, "copies": {"count": 4000000000}}"#,
        r#"{"shape": "ball", "radius": 1, "copies": {"count": 0}}"#,
        r#"{"shape": "tube", "radius": 1, "points": [[0, 0, 0], [0, 0, 0]]}"#,
        r#"{"shape": "coil", "radius": 1, "thickness": 0.1, "height": 2, "turns": 5000}"#,
        r#"{"shape": "flat", "outline": [[0, 0], [1, 0]], "depth": 1}"#,
        r#"{"shape": "script"}"#,
        &long,
        &format!("{many}{}", many.trim_end_matches(", ")),
        "",
    ] {
        assert!(build(&with(shape)).is_err(), "{shape:.80}");
    }
    assert!(build("").is_err() && build("{}").is_err());
    assert!(
        build(&with(r#"{"shape": "ball", "radius": 1}"#).replace("#ffffff", "#é1234")).is_err()
    );
}

/// A description that is damaged at any place is refused or built, and never stops the browser.
#[test]
fn damaged_ones_do_no_harm() {
    let text = get("rocket-engine").unwrap().description;
    let mut state = 1_u64;
    let mut random = |most: usize| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize % most
    };
    let places: Vec<usize> = (text.match_indices(|letter: char| letter.is_ascii_digit()))
        .map(|(at, _)| at)
        .collect();
    for _ in 0..400 {
        let mut text = text.as_bytes().to_vec();
        for _ in 0..1 + random(6) {
            let new = b"09-.e1"[random(6)];
            text[places[random(places.len())]] = new;
        }
        if let Ok(built) = build(str::from_utf8(&text).unwrap()) {
            built.to_bytes();
        }
    }
}

/// What the library uses is what a large model may use, so neither can know a field alone.
#[test]
fn schema_has_all_fields() {
    fn fits(value: &Value, schema: &Value, place: &str) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    let inner = &schema["properties"][name];
                    assert!(!inner.is_null(), "{place}.{name}");
                    fits(value, inner, &format!("{place}.{name}"));
                }
                for needed in schema["required"].as_array().unwrap() {
                    assert!(
                        fields.contains_key(needed.as_str().unwrap()),
                        "{place} {needed}"
                    );
                }
            }
            Value::Array(items) => {
                items
                    .iter()
                    .for_each(|item| fits(item, &schema["items"], place));
            }
            Value::String(text) if !schema["enum"].is_null() => {
                assert!(
                    schema["enum"].as_array().unwrap().contains(&json!(text)),
                    "{place} {text}"
                );
            }
            _ => {}
        }
    }
    for id in IDS {
        let model = serde_json::from_str(get(id).unwrap().description).unwrap();
        fits(&model, &asking::schema(), id);
    }
    assert!(asking::INSTRUCTIONS.len() < 12_000);
}

/// The slowest outlines to fill: a comb and a spiral, with as many points as are let in.
#[test]
fn outlines_take_no_long_time() {
    let comb = |count: usize| {
        let teeth = (0..count - 2).map(|at| [at as f64, if at % 2 == 0 { 9. } else { 1. }]);
        teeth
            .chain([[count as f64, 0.], [-1., 0.]])
            .collect::<Vec<_>>()
    };
    let spiral = |count: usize| {
        let half = count / 2;
        let at = |step: usize, wide: f64| {
            let angle = step as f64 * 0.2;
            let (sin, cos) = angle.sin_cos();
            [cos, sin].map(|part: f64| ((1. + angle + wide) * part * 100.).round() / 100.)
        };
        let out = (0..half).map(|step| at(step, 0.));
        let back = (0..half).rev().map(|step| at(step, 1.));
        out.chain(back).collect::<Vec<_>>()
    };
    for (outline, is_curved, shapes) in [
        (comb(128), true, 2),
        (comb(128), false, 15),
        (spiral(128), true, 2),
        (spiral(128), false, 15),
    ] {
        let shape = json!({"shape": "flat", "outline": outline, "curved": is_curved, "depth": 1});
        let one = shape.to_string();
        let started = std::time::Instant::now();
        let is_built = build(&with(&vec![one.as_str(); shapes].join(", "))).is_ok();
        let took = started.elapsed();
        println!("curved {is_curved}, {shapes} shapes, built {is_built}: {took:?}");
        assert!(took.as_secs() < 2, "{took:?}");
        let error = build(&with(&vec![one.as_str(); shapes * 2].join(", ")))
            .err()
            .unwrap();
        assert!(error.0.contains("outlines"), "{error}");
    }
}

#[test]
fn errors_are_short() {
    let long = "a".repeat(50_000);
    let text = with(r#"{"shape": "ball"}"#).replace("\"b\"", &format!("\"{long}\""));
    assert!(build(&text).err().unwrap().0.len() < 150);
    let text = with(&format!(r#"{{"shape": "{long}"}}"#));
    assert!(build(&text).err().unwrap().0.len() <= 200);
}

#[test]
fn null_is_the_same_as_nothing() {
    let shape = r#"{"shape": "ball", "radius": 1, "at": null, "copies": null, "cut": null}"#;
    assert!(build(&with(shape)).is_ok());
    assert!(build(&with(r#"{"shape": "ball", "radius": null}"#)).is_err());
}

#[test]
fn figures_are_checked() {
    let places = [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.], [0., 0., 4.]];
    let colors = [[1., 0.5, 0.]; 4];
    let sides = [[0, 1, 2], [0, 1, 3], [0, 2, 3], [1, 2, 3]];
    let bytes = figure("a red\u{202e} fox", &places, &colors, &sides)
        .unwrap()
        .to_bytes();
    let json = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let about: Value = serde_json::from_slice(&bytes[8..8 + json]).unwrap();
    assert_eq!(about["title"], "a red fox");
    assert_eq!(about["is_figure"], true);
    assert_eq!(bytes.len(), 8 + json + 4 * 24 + 4 * 12 + 4 * 4);
    assert_eq!(bytes[bytes.len() - 4..], [255, 128, 0, 255]);

    assert!(figure("a", &places, &colors[1..], &sides).is_err());
    assert!(figure("a", &places, &colors, &[]).is_err());
    assert!(figure("a", &places, &colors, &[[0, 1, 4]]).is_err());
    assert!(figure("a", &[[1.; 3]; 4], &colors, &sides).is_err());
    for bad in [f32::NAN, f32::INFINITY, 1e30] {
        let mut places = places;
        places[2][1] = bad;
        assert!(figure("a", &places, &colors, &sides).is_err());
    }
}
