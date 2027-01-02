//! Light words in front of any picture: it gets darker towards the bottom, in a colour of its own,
//! and no more than the words need. How much that is comes from the picture itself.

use crate::mood::look::{Look, Rgb};

/// The words: paper.
pub const WORDS: [f32; 3] = [1.0, 0.992, 0.973];
/// A bit more than the 4.5 of WCAG, as a picture changes a little while it gets better.
const CONTRAST: f32 = 4.7;
/// Even in front of the night, so that the words do not seem to float.
const LEAST: f32 = 0.12;
/// Small words get more.
const MORE: f32 = 0.12;
/// How many steps the shade has from its top to the bottom of the page.
pub const ROWS: usize = 256;

/// How bright a colour is, as WCAG counts it.
pub fn brightness(color: Rgb) -> f32 {
    let [red, green, blue] = color.map(|part| match part {
        part if part <= 0.04045 => part / 12.92,
        part => ((part + 0.055) / 1.055).powf(2.4),
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

pub fn contrast(one: Rgb, other: Rgb) -> f32 {
    let (one, other) = (brightness(one) + 0.05, brightness(other) + 0.05);
    one.max(other) / one.min(other)
}

/// The colour of the sky, as dark as the hour.
pub fn color(look: &Look) -> Rgb {
    let high = look.high();
    let most = high.into_iter().fold(0.05, f32::max);
    let deep = if look.is_night() { 0.11 } else { 0.24 };
    // A deep tone of it and not a grey one, which would look like fog.
    high.map(|part| deep * (0.06 + 0.94 * (part / most).powf(1.7)))
}

/// How strong the shade has to be behind words in front of these pixels. Two in a hundred may be
/// brighter: a flower or a star takes nothing away from a word.
pub fn needed(pixels: &[u8], shade: Rgb) -> f32 {
    let mut pixels: Vec<Rgb> = (pixels.chunks_exact(4))
        .map(|pixel| std::array::from_fn(|part| f32::from(pixel[part]) / 255.0))
        .collect();
    pixels.sort_by(|a, b| brightness(*a).total_cmp(&brightness(*b)));
    let Some(bright) = pixels.get(pixels.len() * 98 / 100) else { return 1.0 };
    let shaded = |strength: f32| std::array::from_fn(|part| bright[part] + (shade[part] - bright[part]) * strength);
    (0..=40)
        .map(|step| step as f32 / 40.0)
        .find(|strength| contrast(WORDS, shaded(*strength)) >= CONTRAST)
        .unwrap_or(1.0)
        .max(LEAST)
}

/// The shade from its top to the bottom of the page. The words begin at `words`, a part of that way.
pub fn rows(shade: Rgb, strength: f32, words: f32) -> Vec<u8> {
    let soft = |part: f32| part * part * (3.0 - 2.0 * part);
    (0..ROWS)
        .flat_map(|row| {
            let at = (row as f32 + 0.5) / ROWS as f32;
            let strength = match at {
                at if at < words => strength * soft(at / words),
                at => strength + MORE * (1.0 - strength) * 2.0 * soft((at - words) / (1.0 - words)),
            };
            let [red, green, blue] = shade.map(|part| (part * strength * 255.0).round() as u8);
            [red, green, blue, (strength * 255.0).round() as u8]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_can_be_read_in_front_of_anything() {
        let shade = [0.11, 0.17, 0.24];
        for pixel in [[255, 255, 255, 255], [250, 200, 60, 255], [90, 160, 240, 255], [8, 12, 30, 255]] {
            let strength = needed(&pixel.repeat(100), shade);
            let rows = rows(shade, strength, 0.4);
            for row in rows.chunks_exact(4).skip(ROWS * 2 / 5 + 1) {
                let left = 1.0 - f32::from(row[3]) / 255.0;
                let seen = std::array::from_fn(|part| (f32::from(pixel[part]) * left + f32::from(row[part])) / 255.0);
                assert!(contrast(WORDS, seen) >= 4.5, "{pixel:?} {seen:?}");
            }
        }
        // A star does not count, and the night stays as it is.
        let mut night = [8, 12, 30, 255].repeat(200);
        night[..4].copy_from_slice(&[255; 4]);
        assert_eq!(needed(&night, shade), LEAST);
    }
}
