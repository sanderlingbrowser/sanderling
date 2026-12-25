//! Checks the faster ways of decoding images in engine/servo-pixels and engine/image-webp.

use std::path::Path;

use pixels::{CorsStatus, RasterImage, load_from_memory, rgba8_premultiply_inplace};

fn load(name: &str) -> RasterImage {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/images")
        .join(name);
    load_from_memory(&std::fs::read(path).unwrap(), CorsStatus::Safe).unwrap()
}

/// How far the pixels are from those of the usual C libraries, at most and on average.
fn difference(name: &str) -> (u8, f64) {
    let image = load(name);
    let expected = load(&format!("{name}.png"));
    assert_eq!(image.metadata, expected.metadata, "{name}");
    assert_eq!(image.is_opaque, expected.is_opaque, "{name}");
    assert_eq!(image.bytes.len(), expected.bytes.len(), "{name}");
    let differences = image.bytes.iter().zip(expected.bytes.iter());
    let differences = differences.map(|(a, b)| a.abs_diff(*b));
    (
        differences.clone().max().unwrap(),
        differences.map(f64::from).sum::<f64>() / image.bytes.len() as f64,
    )
}

#[test]
fn webp_has_exactly_the_right_pixels() {
    for name in [
        "lossy.webp",
        "lossy-rough.webp",
        "lossy-fine.webp",
        "lossless.webp",
        "one-pixel.webp",
        "narrow.webp",
        "alpha.webp",
    ] {
        assert_eq!(difference(name).0, 0, "{name}");
    }
}

#[test]
fn jpeg_has_nearly_the_right_pixels() {
    // The format leaves room for rounding.
    for name in ["photo.jpg", "gray.jpg"] {
        let (_, average) = difference(name);
        assert!(average < 1.0, "{name}: {average}");
    }
}

#[test]
fn broken_images_are_refused_or_cut_short() {
    for name in ["lossy.webp", "alpha.webp", "photo.jpg", "lossless.webp"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/images")
            .join(name);
        let mut file = std::fs::read(path).unwrap();
        // No panic, whatever is in there.
        for length in (0..file.len()).step_by(97) {
            load_from_memory(&file[..length], CorsStatus::Safe);
        }
        for position in (30..file.len()).step_by(61) {
            file[position] ^= 0x5a;
            load_from_memory(&file, CorsStatus::Safe);
        }
    }
}

#[test]
fn colors_are_multiplied_with_alpha() {
    for alpha in 0..=255u8 {
        // Not a multiple of the 16 pixels that are done at once.
        let mut pixels: Vec<u8> = (0..=255)
            .flat_map(|value| [value, 255 - value, value / 2, alpha])
            .chain([alpha, 1, 2, alpha])
            .collect();
        let expected: Vec<u8> = pixels
            .chunks(4)
            .flat_map(|pixel| {
                let [r, g, b] =
                    [0, 1, 2].map(|i| (f64::from(pixel[i]) * f64::from(alpha) / 255.0).round());
                [r as u8, g as u8, b as u8, alpha]
            })
            .collect();
        assert_eq!(rgba8_premultiply_inplace(&mut pixels), alpha == 255);
        assert_eq!(pixels, expected);
    }
}
