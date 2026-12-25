//! Small pictures for the strip: the icons of sites and extensions.

use std::path::Path;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::ImageEncoder;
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
    shrink((width, height), size, |index| {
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

/// Turns a site's icon into a small PNG in base64.
pub fn to_text(image: &Image) -> Option<String> {
    const SIZE: u32 = 32;
    let small = favicon(image, SIZE)?;
    let pixels: Vec<u8> = small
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
        .write_image(&pixels, SIZE, SIZE, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(BASE64_STANDARD.encode(png))
}

fn from_bytes(bytes: &[u8], size: u32) -> Option<Pixmap> {
    let image = image::load_from_memory(bytes).ok()?;
    let image = image.into_rgba8();
    let side = |length: u32| length as usize;
    let data = image.as_raw();
    shrink((side(image.width()), side(image.height())), size, |index| {
        let start = index * 4;
        [
            data[start],
            data[start + 1],
            data[start + 2],
            data[start + 3],
        ]
    })
}

/// Makes a picture that fits in a square, each pixel the average of those it stands for.
fn shrink(
    (width, height): (usize, usize),
    size: u32,
    pixel: impl Fn(usize) -> [u8; 4],
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let side = u16::try_from(size).ok()?;
    let size = usize::from(side);
    let mut pixels = Vec::with_capacity(size * size);
    // At least one pixel, for pictures smaller than the result.
    let range = |place: usize, length: usize| {
        let start = place * length / size;
        start..((place + 1) * length / size).max(start + 1)
    };
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0_usize; 4];
            let mut count = 0;
            for source_y in range(y, height) {
                for source_x in range(x, width) {
                    let [red, green, blue, alpha] = pixel(source_y * width + source_x);
                    let alpha = usize::from(alpha);
                    for (sum, value) in sum.iter_mut().zip([red, green, blue]) {
                        *sum += usize::from(value) * alpha / 255;
                    }
                    sum[3] += alpha;
                    count += 1;
                }
            }
            let [r, g, b, a] = sum.map(|sum| (sum / count) as u8);
            pixels.push(PremulRgba8 { r, g, b, a });
        }
    }
    Some(Pixmap::from_parts(pixels, side, side))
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
    fn shrinks_to_the_average() {
        // Two by two, one of them see-through.
        let pixels = [[200, 0, 0, 255], [0; 4], [200, 0, 0, 255], [200, 0, 0, 255]];
        let small = shrink((2, 2), 1, |index| pixels[index]).unwrap();
        let pixel = small.data()[0];
        assert_eq!((pixel.r, pixel.g, pixel.a), (150, 0, 191));
        let large = shrink((2, 2), 4, |index| pixels[index]).unwrap();
        assert_eq!((large.width(), large.height()), (4, 4));
        assert_eq!(large.data()[3].a, 0);
        assert!(shrink((0, 2), 4, |_| [0; 4]).is_none());
    }
}
