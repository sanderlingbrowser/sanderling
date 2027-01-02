//! Takes the thing out of its picture, and later lays the picture's sharp colors on the figure.

use crate::picture::SIDE;
use crate::solid::Solid;

/// The ground that the picture model is asked for. Nothing in the figure may look like it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Green,
    Blue,
}

impl Ground {
    /// Blue for what is likely green.
    pub fn of(wish: &str) -> Ground {
        const GREEN: &[&str] = &[
            "green", "frog", "toad", "cactus", "succulent", "bonsai", "tree", "forest", "jungle",
            "leaf", "leaves", "plant", "flower", "rose", "tulip", "daisy", "garden", "grass",
            "clover", "palm", "pine", "pineapple", "bamboo", "vine", "moss", "island", "turtle",
            "tortoise", "crocodile", "alligator", "lizard", "gecko", "iguana", "chameleon",
            "snake", "dinosaur", "dino", "rex", "raptor", "dragon", "caterpillar", "grasshopper",
            "mantis", "parrot", "lettuce", "broccoli", "avocado", "cucumber", "kiwi", "lime",
            "pear", "apple", "strawberry", "watermelon", "melon", "pepper", "carrot", "pumpkin",
            "pickle", "olive", "peas", "cabbage", "salad", "vegetable", "alien", "goblin", "ogre",
            "orc", "zombie", "elf", "emerald", "mint", "christmas", "cucumbers", "slime",
        ];
        let small = wish.to_lowercase();
        let green = small
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| GREEN.contains(&w) || w.strip_suffix('s').is_some_and(|w| GREEN.contains(&w)));
        if green { Ground::Blue } else { Ground::Green }
    }

    pub fn words(self) -> &'static str {
        match self {
            Ground::Green => "plain solid bright green background, green screen",
            Ground::Blue => "plain solid bright blue background, blue screen",
        }
    }

    /// How much a color is the ground's: 0 for white or gray, about a half for the ground. Its
    /// shadow is as colorful, only darker.
    fn share(self, [r, g, b]: [f32; 3]) -> f32 {
        match self {
            Ground::Green => (g - r.max(b)) / g.max(0.22),
            Ground::Blue if b > g => (b - r) / b.max(0.22) * 0.65,
            Ground::Blue => 0.0,
        }
    }

    /// Takes away the light that fell from the ground onto the thing.
    fn clean(self, [r, g, b]: [f32; 3]) -> [f32; 3] {
        let c = match self {
            Ground::Green => [r, g.min(r.max(b)), b],
            Ground::Blue => [r, g, b.min(r.max(g))],
        };
        // White turns yellow by that, so what is nearly white becomes more so.
        let most = c[0].max(c[1]).max(c[2]);
        let least = c[0].min(c[1]).min(c[2]);
        if self == Ground::Blue || c[2] > least {
            return c;
        }
        let pale = ((0.34 - (most - least) / most.max(0.01)) * 5.0).clamp(0.0, 0.75);
        c.map(|v| v + (most * 0.97 - v) * pale)
    }
}

/// The thing alone in the middle of even gray.
pub struct Cut {
    pub picture: Vec<f32>,
    /// True where there is something.
    pub thing: Vec<bool>,
}

const ALL: usize = SIDE * SIDE;

/// The up to four pixels next to one.
fn beside(i: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % SIDE, i / SIDE);
    let all = [
        (x > 0).then(|| i - 1),
        (x + 1 < SIDE).then(|| i + 1),
        (y > 0).then(|| i - SIDE),
        (y + 1 < SIDE).then(|| i + SIDE),
    ];
    all.into_iter().flatten()
}

pub fn cut(picture: &[f32], ground: Ground) -> Option<Cut> {
    let at = |i: usize| [picture[i * 3], picture[i * 3 + 1], picture[i * 3 + 2]];
    let frame = || (0..SIDE).flat_map(|i| [i, ALL - 1 - i, i * SIDE, i * SIDE + SIDE - 1]);
    let tone = |i: usize| {
        let c = at(i);
        let sum = c.iter().sum::<f32>().max(0.02);
        [c[0] / sum, c[1] / sum, sum]
    };
    let usual = [0, 1, 2].map(|k| {
        let mut all: Vec<f32> = frame().map(|i| tone(i)[k]).collect();
        all.sort_unstable_by(f32::total_cmp);
        all[all.len() / 2]
    });
    // How far a color is from the frame's, as light or darker.
    let far = |i: usize| (tone(i)[0] - usual[0]).hypot(tone(i)[1] - usual[1]);
    // No shadow is darker than that, but black things are, with a shine of the ground.
    let is_light = |i: usize| tone(i)[2] > usual[2] * 0.36;
    // The light of a blue ground makes dark things blue too, but another blue.
    let most = if ground == Ground::Blue { 0.11 } else { 1.0 };
    let share: Vec<f32> =
        (0..ALL).map(|i| if is_light(i) && far(i) < most { ground.share(at(i)) } else { 0.0 }).collect();
    let mut out = vec![false; ALL];
    // Surely ground, and from there on also what is only a little less so.
    let mut next: Vec<usize> = (0..ALL).filter(|i| share[*i] > 0.34).collect();
    while let Some(i) = next.pop() {
        if out[i] || share[i] < 0.29 {
            continue;
        }
        out[i] = true;
        next.extend(beside(i));
    }
    // What is left of it has the color of the frame and goes up to the frame.
    let is_ground = |i: usize| {
        let near = if ground == Ground::Blue { 0.08 } else { 0.045 };
        far(i) < near && is_light(i) && tone(i)[2] < usual[2] * 1.3
    };
    let mut seen = vec![false; ALL];
    let mut next: Vec<usize> = frame().collect();
    while let Some(i) = next.pop() {
        if seen[i] || !(out[i] || is_ground(i)) {
            continue;
        }
        seen[i] = true;
        out[i] = true;
        next.extend(beside(i));
    }
    // Sometimes the ground has got another color, such as olive, and would stay as a wall.
    if frame().filter(|i| out[*i]).count() < SIDE * 4 * 6 / 10 {
        return None;
    }
    // The edge has a bit of both.
    for _ in 0..2 {
        let edge: Vec<usize> = (SIDE + 1..ALL - SIDE - 1)
            .filter(|i| !out[*i] && [i - 1, i + 1, i - SIDE, i + SIDE].iter().any(|j| out[*j]))
            .collect();
        edge.into_iter().for_each(|i| out[i] = true);
    }
    crumbs(&mut out);
    let (mut low, mut high, mut count) = ([SIDE; 2], [0; 2], 0);
    for i in (0..ALL).filter(|i| !out[*i]) {
        for (k, v) in [i % SIDE, i / SIDE].into_iter().enumerate() {
            low[k] = low[k].min(v);
            high[k] = high[k].max(v);
        }
        count += 1;
    }
    let taken = count as f32 / ALL as f32;
    if !(0.015..0.93).contains(&taken) {
        return None;
    }
    let size = (0..2).map(|k| high[k] - low[k]).max()? as f32 / 0.85;
    let middle = [0, 1].map(|k| (low[k] + high[k]) as f32 * 0.5);
    let gray = ([0.5; 3], false);
    let get = |x: f32, y: f32| {
        let inside = |v: f32| (0.0..SIDE as f32).contains(&v);
        if !inside(x) || !inside(y) {
            return gray;
        }
        let i = y as usize * SIDE + x as usize;
        if out[i] { gray } else { (ground.clean(at(i)), true) }
    };
    let mut cut = Cut { picture: Vec::with_capacity(ALL * 3), thing: Vec::new() };
    for i in 0..ALL {
        let place = |v: usize, k: usize| {
            middle[k] + ((v as f32 + 0.5) / SIDE as f32 - 0.5) * size
        };
        let (x, y) = (place(i % SIDE, 0), place(i / SIDE, 1));
        let (left, top) = (x.floor(), y.floor());
        let (r, d) = (x - left, y - top);
        let mut color = [0.0; 3];
        let mut much = 0.0;
        for (x, y, share) in [
            (left, top, (1.0 - r) * (1.0 - d)),
            (left + 1.0, top, r * (1.0 - d)),
            (left, top + 1.0, (1.0 - r) * d),
            (left + 1.0, top + 1.0, r * d),
        ] {
            let (c, thing) = get(x, y);
            color.iter_mut().zip(c).for_each(|(a, b)| *a += b * share);
            much += if thing { share } else { 0.0 };
        }
        cut.picture.extend(color);
        cut.thing.push(much > 0.99);
    }
    Some(cut)
}

/// Small bits away from the thing are rests of the ground.
fn crumbs(out: &mut [bool]) {
    let mut group = vec![0u32; ALL];
    let mut sizes = vec![0usize];
    for start in 0..ALL {
        if out[start] || group[start] != 0 {
            continue;
        }
        let name = sizes.len() as u32;
        let mut next = vec![start];
        group[start] = name;
        let mut size = 0;
        while let Some(i) = next.pop() {
            size += 1;
            for j in beside(i) {
                if !out[j] && group[j] == 0 {
                    group[j] = name;
                    next.push(j);
                }
            }
        }
        sizes.push(size);
    }
    let most = sizes.iter().copied().max().unwrap_or(0);
    for (o, g) in out.iter_mut().zip(&group) {
        if *g != 0 && sizes[*g as usize] * 100 < most {
            *o = true;
        }
    }
}

/// Where each corner is in the picture, from 0 to 1, and how much of its color to take from
/// there: only what faces us and is in front.
pub fn lay(solid: &Solid, cut: &Cut) -> Vec<[f32; 3]> {
    // Found by laying figures over their pictures.
    const EYE: f32 = 1.83 / 0.87;
    let wide = 0.5 / 20f32.to_radians().tan();
    let mut flat: Vec<[f32; 3]> = (solid.at.iter())
        .map(|p| {
            let far = EYE - p[0];
            [0.5 + p[1] * wide / far, 0.5 - p[2] * wide / far, far]
        })
        .collect();
    // The model is a little unsure about the size, so lay one outline over the other.
    for k in 0..2 {
        let side = |i: usize| if k == 0 { i % SIDE } else { i / SIDE };
        let places = || (0..ALL).filter(|i| cut.thing[*i]).map(side);
        let (Some(a), Some(b)) = (places().min(), places().max()) else { break };
        let (a, b) = (a as f32 / SIDE as f32, (b + 1) as f32 / SIDE as f32);
        let mut all: Vec<f32> = flat.iter().map(|p| p[k]).collect();
        if all.is_empty() {
            break;
        }
        all.sort_by(f32::total_cmp);
        let some = all.len() / 1000;
        let (c, d) = (all[some], all[all.len() - 1 - some]);
        let size = ((b - a) / (d - c).max(0.01)).clamp(0.85, 1.18);
        flat.iter_mut().for_each(|p| p[k] = (p[k] - (c + d) * 0.5) * size + (a + b) * 0.5);
    }
    const ROUGH: usize = 192;
    let cell = |p: &[f32; 3], n: usize| {
        let inside = |v: f32| (0.0..1.0).contains(&v);
        (inside(p[0]) && inside(p[1]))
            .then(|| ((p[0] * n as f32) as usize, (p[1] * n as f32) as usize))
    };
    let mut near = vec![f32::MAX; ROUGH * ROUGH];
    for t in &solid.triangles {
        let t = t.map(|i| flat[i as usize]);
        for [a, b, c] in [
            [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.34, 0.33, 0.33],
            [0.5, 0.5, 0.0], [0.0, 0.5, 0.5], [0.5, 0.0, 0.5],
        ] {
            let p: [f32; 3] = std::array::from_fn(|k| t[0][k] * a + t[1][k] * b + t[2][k] * c);
            if let Some((x, y)) = cell(&p, ROUGH) {
                near[y * ROUGH + x] = near[y * ROUGH + x].min(p[2]);
            }
        }
    }
    (flat.iter().zip(&solid.normals).zip(&solid.at))
        .map(|((p, n), at)| {
            let eye = [EYE - at[0], -at[1], -at[2]];
            let long = eye.iter().map(|v| v * v).sum::<f32>().sqrt();
            let facing = n.iter().zip(eye).map(|(a, b)| a * b).sum::<f32>() / long;
            let front =
                cell(p, ROUGH).is_some_and(|(x, y)| p[2] < near[y * ROUGH + x] + 0.06);
            let inside = cell(p, SIDE).is_some_and(|(x, y)| {
                (3..SIDE - 3).contains(&x)
                    && (3..SIDE - 3).contains(&y)
                    && [(3, 3), (0, 3), (6, 3), (3, 0), (3, 6)]
                        .iter()
                        .all(|(a, b)| cut.thing[(y + b - 3) * SIDE + x + a - 3])
            });
            let much = if front && inside { ((facing - 0.2) / 0.3).clamp(0.0, 1.0) } else { 0.0 };
            [p[0], p[1], much]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_ground_and_its_shadow_away() {
        for (ground, color) in
            [(Ground::Green, [0.35, 0.75, 0.25]), (Ground::Blue, [0.15, 0.56, 0.77])]
        {
            let mut picture = Vec::new();
            for i in 0..ALL {
                let (x, y) = (i % SIDE, i / SIDE);
                let white = (200..300).contains(&x) && (100..400).contains(&y);
                let shadow = y > 380 && x > 300;
                picture.extend(match (white, shadow) {
                    (true, _) => [0.95, 0.95, 0.93],
                    (_, true) => color.map(|v| v * 0.4),
                    _ => color,
                });
            }
            let cut = cut(&picture, ground).unwrap();
            // It is three times as high as wide.
            let share = cut.thing.iter().filter(|t| **t).count() as f32 / ALL as f32;
            assert!((share - 0.85 * 0.85 / 3.0).abs() < 0.01, "{share}");
            assert!(cut.thing[ALL / 2 + SIDE / 2] && !cut.thing[0]);
            // Nothing there, or nothing but the thing.
            assert!(super::cut(&color.repeat(ALL), ground).is_none());
            assert!(super::cut(&[0.9; ALL * 3], ground).is_none());
        }
    }

    #[test]
    fn green_things_stand_on_blue() {
        assert_eq!(Ground::of("a Frog with a crown"), Ground::Blue);
        assert_eq!(Ground::of("two cactuses, and trees"), Ground::Blue);
        assert_eq!(Ground::of("a fox wearing headphones"), Ground::Green);
    }
}
