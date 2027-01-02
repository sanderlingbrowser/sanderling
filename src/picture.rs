//! Small pictures for the strip: the icons of sites and extensions.

use std::io::Cursor;
use std::path::Path;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader, RgbaImage};
use net::image_cache::draw_svg_file;
use serde_json::Value;
use servo::{Image, PixelFormat};
use vello_cpu::Pixmap;
use vello_cpu::color::{PremulRgba8, parse_color};

use crate::canvas::Color;

/// The largest icon file that is read.
const LARGEST_FILE: u64 = 4 << 20;

/// A site's icon.
pub fn favicon(image: &Image, size: u32) -> Option<Pixmap> {
    let channels = match image.format {
        PixelFormat::K8 => 1,
        PixelFormat::KA8 => 2,
        PixelFormat::RGB8 => 3,
        PixelFormat::RGBA8 | PixelFormat::BGRA8 => 4,
    };
    let data = image.data();
    let (width, height) = (image.width as usize, image.height as usize);
    if data.len() < width * height * channels {
        return None;
    }
    resize((width, height), size, |index| {
        let pixel = &data[index * channels..(index + 1) * channels];
        match image.format {
            PixelFormat::K8 => [pixel[0], pixel[0], pixel[0], 255],
            PixelFormat::KA8 => [pixel[0], pixel[0], pixel[0], pixel[1]],
            PixelFormat::RGB8 => [pixel[0], pixel[1], pixel[2], 255],
            PixelFormat::RGBA8 => [pixel[0], pixel[1], pixel[2], pixel[3]],
            PixelFormat::BGRA8 => [pixel[2], pixel[1], pixel[0], pixel[3]],
        }
    })
}

/// The icon in a file.
pub fn from_file(path: &Path, size: u32) -> Option<Pixmap> {
    if path.metadata().ok()?.len() > LARGEST_FILE {
        return None;
    }
    from_bytes(&std::fs::read(path).ok()?, size)
}

/// A picture from what `to_text` makes.
pub fn from_text(text: &str, size: u32) -> Option<Pixmap> {
    from_bytes(&BASE64_STANDARD.decode(text).ok()?, size)
}

/// How wide a site's icon is kept, at most: what the start page needs on a screen with two pixels
/// for each, and what the bookmarks bar needs there.
pub const LARGE: u32 = 64;
pub const SMALL: u32 = 32;

/// How wide `to_text` makes an icon. One that is smaller stays as it is.
pub fn kept_size(image: &Image, most: u32) -> u32 {
    image.width.max(image.height).min(most)
}

/// Turns a site's icon into a small PNG in base64.
pub fn to_text(image: &Image, most: u32) -> Option<String> {
    let size = kept_size(image, most);
    encode(&favicon(image, size)?)
}

/// A picture file as it is shown, for the clipboard. An animation becomes its first picture.
pub fn whole(bytes: &[u8]) -> Option<RgbaImage> {
    /// How many pixels it can have. Each takes four bytes, once here and once in the clipboard.
    const MOST_PIXELS: u64 = 100_000_000;

    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    if reader.format().is_none() {
        let (width, height, pixels) = draw_svg_file(bytes)?;
        return RgbaImage::from_raw(width, height, pixels);
    }
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    // Photos can lie on their side, with a note that says so.
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image.into_rgba8())
}

fn encode(picture: &Pixmap) -> Option<String> {
    let pixels: Vec<u8> = picture
        .data()
        .iter()
        .flat_map(|pixel| {
            let whole = |part: u8| match pixel.a {
                0 => 0,
                alpha => (u32::from(part) * 255 / u32::from(alpha)).min(255) as u8,
            };
            [whole(pixel.r), whole(pixel.g), whole(pixel.b), pixel.a]
        })
        .collect();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            &pixels,
            picture.width().into(),
            picture.height().into(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(BASE64_STANDARD.encode(png))
}

/// Whether this is a PNG file of exactly this width and height, without mistakes.
pub fn is_png(bytes: &[u8], size: u32) -> bool {
    let reader = || ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    // First, as a small file can say that it is huge.
    reader().into_dimensions().is_ok_and(|dimensions| dimensions == (size, size))
        && reader().decode().is_ok()
}

pub fn from_bytes(bytes: &[u8], size: u32) -> Option<Pixmap> {
    let image = image::load_from_memory(bytes).ok()?;
    let image = image.into_rgba8();
    let side = |length: u32| length as usize;
    let data = image.as_raw();
    resize((side(image.width()), side(image.height())), size, |index| {
        let start = index * 4;
        [
            data[start],
            data[start + 1],
            data[start + 2],
            data[start + 3],
        ]
    })
}

/// Makes a square picture of this size from one of any size, larger or smaller.
///
/// Each pixel is a weighted mean of those around its place, so edges stay smooth instead of turning
/// into steps when the size grows by a part of a pixel, as from 32 to 40.
fn resize(
    (width, height): (usize, usize),
    size: u32,
    pixel: impl Fn(usize) -> [u8; 4],
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let side = u16::try_from(size).ok()?;
    let size = usize::from(side);
    let columns = weights(width, size);
    let rows = weights(height, size);
    let mut sums = vec![[0.0_f32; 4]; size * size];
    let mut line = vec![[0.0_f32; 4]; width];
    for source_y in 0..height {
        // Colours count as much as they can be seen.
        for (x, value) in line.iter_mut().enumerate() {
            let [red, green, blue, alpha] = pixel(source_y * width + x).map(f32::from);
            let part = alpha / 255.0;
            *value = [red * part, green * part, blue * part, alpha];
        }
        let narrow: Vec<_> = columns.iter().map(|column| column.mean(&line)).collect();
        for (row, sums) in rows.iter().zip(sums.chunks_mut(size)) {
            let Some(weight) = row.of(source_y) else {
                continue;
            };
            for (sum, value) in sums.iter_mut().zip(&narrow) {
                add(sum, value, weight);
            }
        }
    }
    let pixels = sums.into_iter().map(|[r, g, b, a]| {
        // The weights below zero can lead a little past the ends.
        let a = a.round().clamp(0.0, 255.0);
        let [r, g, b] = [r, g, b].map(|part| part.round().clamp(0.0, a) as u8);
        PremulRgba8 {
            r,
            g,
            b,
            a: a as u8,
        }
    });
    Some(Pixmap::from_parts(pixels.collect(), side, side))
}

fn add(sum: &mut [f32; 4], value: &[f32; 4], weight: f32) {
    for (sum, part) in sum.iter_mut().zip(value) {
        *sum += part * weight;
    }
}

/// How much the pixels of a line count for one pixel of the result. Together that is 1.
struct Weights {
    start: usize,
    weights: Vec<f32>,
}

impl Weights {
    fn of(&self, place: usize) -> Option<f32> {
        self.weights.get(place.checked_sub(self.start)?).copied()
    }

    fn mean(&self, line: &[[f32; 4]]) -> [f32; 4] {
        let mut sum = [0.0; 4];
        for (value, weight) in line[self.start..].iter().zip(&self.weights) {
            add(&mut sum, value, *weight);
        }
        sum
    }
}

/// For each pixel of a line of `size` pixels, made from one of `length`.
fn weights(length: usize, size: usize) -> Vec<Weights> {
    let step = length as f32 / size as f32;
    // A smaller result takes in everything between its pixels.
    let reach = step.max(1.0);
    let of_place = |place: usize| {
        let center = (place as f32 + 0.5) * step - 0.5;
        let start = (center - 2.0 * reach).ceil().max(0.0) as usize;
        let end = ((center + 2.0 * reach).floor() as usize).min(length - 1);
        let mut weights: Vec<_> = (start..=end)
            .map(|source| catmull_rom((source as f32 - center) / reach))
            .collect();
        let sum: f32 = weights.iter().sum();
        weights.iter_mut().for_each(|weight| *weight /= sum);
        Weights { start, weights }
    };
    (0..size).map(of_place).collect()
}

/// The Catmull-Rom curve: keeps edges crisp, and leaves a picture of the right size as it is.
fn catmull_rom(distance: f32) -> f32 {
    let x = distance.abs();
    if x < 1.0 {
        (1.5 * x - 2.5) * x * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

/// A colour that an extension gave: in CSS, or as an array with red, green, blue and alpha.
pub fn color(value: &Value) -> Option<Color> {
    match value {
        Value::String(css) => Some(parse_color(css).ok()?.to_alpha_color()),
        Value::Array(parts) => {
            let part = |index: usize| Some(parts.get(index)?.as_f64()?.clamp(0.0, 255.0) as u8);
            let alpha = part(3).unwrap_or(255);
            Some(Color::from_rgba8(part(0)?, part(1)?, part(2)?, alpha))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn colors() {
        let red = Color::from_rgb8(255, 0, 0).to_rgba8();
        for value in [json!("red"), json!("#f00"), json!([255, 0, 0, 255])] {
            assert_eq!(color(&value).unwrap().to_rgba8(), red);
        }
        assert!(color(&json!(null)).is_none());
        assert!(color(&json!([1])).is_none());
        assert!(color(&json!("no color")).is_none());
    }

    #[test]
    fn whole_pictures() {
        use image::ImageFormat::{Bmp, Gif, Png, WebP};

        let color = |x, y| image::Rgba([x as u8 * 80, y as u8 * 80, 7, 255]);
        let picture = RgbaImage::from_fn(3, 2, color);
        for format in [Bmp, Gif, Png, WebP] {
            let mut file = Cursor::new(Vec::new());
            picture.write_to(&mut file, format).unwrap();
            assert_eq!(whole(file.get_ref()), Some(picture.clone()), "{format:?}");
        }
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='2'>\
            <path d='M0 0h2v2H0z' fill='red'/></svg>";
        let drawn = whole(svg.as_bytes()).unwrap();
        assert_eq!(drawn.dimensions(), (4, 2));
        assert_eq!(drawn.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(drawn.get_pixel(3, 0).0[3], 0);
        // It gets nothing from the user's disk.
        let path = std::env::temp_dir().join(format!("sanderling-picture-{}.png", std::process::id()));
        picture.save(&path).unwrap();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='3' height='2'><image href='{}' width='3' height='2'/></svg>",
            path.display()
        );
        let drawn = whole(svg.as_bytes()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(drawn.pixels().all(|pixel| pixel.0[3] == 0));
        // Nor does one of a huge size, or with thousands of groups in each other, end the browser.
        let mut huge = Cursor::new(Vec::new());
        picture.write_to(&mut huge, Bmp).unwrap();
        let mut huge = huge.into_inner();
        huge[18..26].copy_from_slice(&[0, 0, 1, 0, 0, 0, 1, 0]);
        assert!(whole(&huge).is_none());
        let deep = 20_000;
        let deep = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='2'>{}{}</svg>",
            "<g opacity='.9'>".repeat(deep),
            "</g>".repeat(deep)
        );
        whole(deep.as_bytes());
        assert!(whole(b"<html>no picture").is_none());
        assert!(whole(b"").is_none());
    }

    #[test]
    fn smaller_and_larger() {
        // Two by two, one of them see-through.
        let pixels = [[200, 0, 0, 255], [0; 4], [200, 0, 0, 255], [200, 0, 0, 255]];
        let small = resize((2, 2), 1, |index| pixels[index]).unwrap();
        let pixel = small.data()[0];
        assert_eq!((pixel.r, pixel.g, pixel.a), (150, 0, 191));
        let same = resize((2, 2), 2, |index| pixels[index]).unwrap();
        for (pixel, [red, _, _, alpha]) in same.data().iter().zip(pixels) {
            assert_eq!((pixel.r, pixel.a), (red, alpha));
        }
        let large = resize((2, 2), 4, |index| pixels[index]).unwrap();
        assert_eq!((large.width(), large.height()), (4, 4));
        assert_eq!(large.data()[3].a, 0);
        assert!(resize((0, 2), 4, |_| [0; 4]).is_none());
        for size in [1, 7, 20, 40, 300] {
            let plain = resize((33, 5), size, |_| [90, 60, 30, 255]).unwrap();
            let is_same =
                |pixel: &PremulRgba8| (pixel.r, pixel.g, pixel.b, pixel.a) == (90, 60, 30, 255);
            assert!(plain.data().iter().all(is_same), "{size}");
        }
    }

    #[test]
    fn larger_without_steps() {
        // A slanted edge. With steps, neighbours in a row are the same or black and white.
        let edge = |index: usize| {
            let (x, y) = (index % 32, index / 32);
            let gray = (128 + 64 * (x as i32 - y as i32)).clamp(0, 255) as u8;
            [gray, gray, gray, 255]
        };
        let large = resize((32, 32), 40, edge).unwrap();
        for (y, row) in large.data().chunks(40).enumerate().skip(4).take(32) {
            // It crosses the middle where it should.
            let (left, right) = (row[y - 2].r, row[y + 2].r);
            assert!(left < 40 && right > 215, "{y}: {left} {right}");
            assert!((100..=156).contains(&row[y].r), "{y}: {}", row[y].r);
        }
    }

    #[test]
    fn kept_icons_look_the_same() {
        // Half see-through.
        let icon = resize((48, 48), 48, |_| [10, 200, 90, 128]).unwrap();
        let again = from_text(&encode(&icon).unwrap(), 48).unwrap();
        for (pixel, kept) in again.data().iter().zip(icon.data()) {
            assert_eq!(pixel.a, kept.a);
            assert!(pixel.g.abs_diff(kept.g) <= 1, "{} {}", pixel.g, kept.g);
        }
    }
}
