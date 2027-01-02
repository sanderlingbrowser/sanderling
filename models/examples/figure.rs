//! Writes a painted figure as the page would get it, for trying the page.

fn main() {
    let (rings, sides) = (120u32, 160u32);
    let mut places = Vec::new();
    let mut colors = Vec::new();
    for ring in 0..=rings {
        for side in 0..sides {
            let (up, around) = (
                ring as f32 / rings as f32 * std::f32::consts::PI,
                side as f32 / sides as f32 * std::f32::consts::TAU,
            );
            let size = 1. + 0.18 * (5. * around).sin() * up.sin().powi(2);
            places.push([
                size * up.sin() * around.sin(),
                -up.cos() * 1.2,
                size * up.sin() * around.cos(),
            ]);
            let stripe = (up * 9.).sin() > 0.;
            colors.push(if stripe { [0.9, 0.45, 0.15] } else { [0.98, 0.95, 0.9] });
        }
    }
    let mut triangles = Vec::new();
    for ring in 0..rings {
        for side in 0..sides {
            let next = (side + 1) % sides;
            let (a, b) = (ring * sides + side, ring * sides + next);
            triangles.extend([[a, b, a + sides], [b, b + sides, a + sides]]);
        }
    }
    let output = std::env::args().nth(1).expect("a file to write");
    let built = sanderling_models::figure("a striped pumpkin", &places, &colors, &triangles);
    std::fs::write(output, built.expect("is complete").to_bytes()).expect("can be written");
}
