/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use euclid::default::{Rect, Size2D};
use image::codecs::png::PngEncoder;
use image::imageops::{FilterType, resize};
use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Rgba};
use pixels::{
    CorsStatus, FilterQuality, Multiply, Snapshot, SnapshotAlphaMode, SnapshotPixelFormat,
    flip_y_rgba8_image_inplace, load_from_memory, multiply_u8_color, rgba8_premultiply_inplace,
    scale_rgba8_image, transform_inplace, unmultiply_inplace,
};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const YELLOW: [u8; 4] = [255, 255, 0, 255];

const COLORS: [[u8; 4]; 4] = [RED, GREEN, BLUE, YELLOW];

fn create_rgba8_image(number_of_pixels: usize) -> Vec<u8> {
    (0..number_of_pixels)
        .map(|i| COLORS[i % 4])
        .flatten()
        .collect()
}

#[test]
fn test_flip_y_rgba8_image_inplace() {
    // | R G | B Y | -> | B Y | R G |
    let mut image2x2 = create_rgba8_image(4);

    flip_y_rgba8_image_inplace(Size2D::new(2, 2), &mut image2x2);

    assert_eq!(
        &image2x2[0..4],
        &BLUE,
        "Expected blue color at [0, 0] (image2x2)"
    );
    assert_eq!(
        &image2x2[12..16],
        &GREEN,
        "Expected green color at [1, 1] (image2x2)"
    );

    // | R G B | Y R G | B Y R | -> | B Y R | Y R G | R G B |
    let mut image3x3 = create_rgba8_image(9);

    flip_y_rgba8_image_inplace(Size2D::new(3, 3), &mut image3x3);

    assert_eq!(
        &image3x3[0..4],
        &BLUE,
        "Expected blue color at [0, 0] (image3x3)"
    );
    assert_eq!(
        &image3x3[16..20],
        &RED,
        "Expected red color at [1, 1] (image3x3)"
    );
    assert_eq!(
        &image3x3[32..36],
        &BLUE,
        "Expected blue color at [2, 2] (image3x3)"
    );
}

fn encode_png(pixels: &[u8], width: u32, color_type: ExtendedColorType) -> Vec<u8> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(pixels, width, 1, color_type)
        .expect("a single-row image of matching length encodes");
    png
}

#[test]
fn test_decoded_image_premultiplication() {
    let rgb = encode_png(&[10, 20, 30, 40, 50, 60], 2, ExtendedColorType::Rgb8);
    let rgb = load_from_memory(&rgb, CorsStatus::Safe).expect("encoded PNG decodes");
    assert!(rgb.is_opaque, "an image without alpha is opaque");
    assert_eq!(*rgb.bytes, [10, 20, 30, 255, 40, 50, 60, 255]);

    let [r, g, b, a] = [200, 100, 50, 128];
    let rgba = encode_png(&[r, g, b, a, 1, 2, 3, 255], 2, ExtendedColorType::Rgba8);
    let rgba = load_from_memory(&rgba, CorsStatus::Safe).expect("encoded PNG decodes");
    assert!(
        !rgba.is_opaque,
        "an image with a translucent pixel is not opaque"
    );
    assert_eq!(
        *rgba.bytes,
        [
            multiply_u8_color(r, a),
            multiply_u8_color(g, a),
            multiply_u8_color(b, a),
            a,
            1,
            2,
            3,
            255
        ]
    );
}

#[test]
fn test_rgba8_premultiply_inplace() {
    // Every color under every alpha, with distinct channels.
    let pixels: Vec<u8> = (0..=u8::MAX)
        .flat_map(|alpha| (0..=u8::MAX).map(move |color| [color, !color, color / 3, alpha]))
        .flatten()
        .collect();
    let expected: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            [
                multiply_u8_color(r, a),
                multiply_u8_color(g, a),
                multiply_u8_color(b, a),
                a,
            ]
        })
        .collect();
    let mut premultiplied = pixels;
    assert!(!rgba8_premultiply_inplace(&mut premultiplied));
    assert_eq!(premultiplied, expected);

    let opaque: Vec<u8> = (0..=u8::MAX)
        .flat_map(|color| [color, !color, color / 3, u8::MAX])
        .collect();
    let mut premultiplied = opaque.clone();
    assert!(rgba8_premultiply_inplace(&mut premultiplied));
    assert_eq!(premultiplied, opaque);
}

#[test]
fn test_unmultiply_then_premultiply_restores_pixels() {
    // Every valid premultiplied color under every non-zero alpha.
    let premultiplied: Vec<u8> = (1..=u8::MAX)
        .flat_map(|alpha| (0..=alpha).map(move |color| [color, color, color, alpha]))
        .flatten()
        .collect();

    let mut pixels = premultiplied.clone();
    unmultiply_inplace::<false>(&mut pixels);
    rgba8_premultiply_inplace(&mut pixels);
    assert_eq!(pixels, premultiplied, "unmultiply_inplace");

    let mut pixels = premultiplied.clone();
    transform_inplace(&mut pixels, Multiply::UnMultiply, false, false);
    transform_inplace(&mut pixels, Multiply::PreMultiply, false, false);
    assert_eq!(pixels, premultiplied, "transform_inplace");
}

#[test]
fn test_unmultiply_matches_rounded_division() {
    // Every color under every alpha, including colors above their alpha.
    let pixels: Vec<u8> = (0..=u8::MAX)
        .flat_map(|alpha| (0..=u8::MAX).map(move |color| [color, !color, color / 3, alpha]))
        .flatten()
        .collect();
    let expected: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let unmultiply = |c: u8| match a {
                0 => c,
                _ => ((c as u32 * 255 + a as u32 / 2) / a as u32) as u8,
            };
            [unmultiply(r), unmultiply(g), unmultiply(b), a]
        })
        .collect();

    let mut unmultiplied = pixels.clone();
    unmultiply_inplace::<false>(&mut unmultiplied);
    assert_eq!(unmultiplied, expected, "unmultiply_inplace");

    let mut unmultiplied = pixels;
    transform_inplace(&mut unmultiplied, Multiply::UnMultiply, false, false);
    assert_eq!(unmultiplied, expected, "transform_inplace");
}

/// Scaling row by row gives exactly what the `image` crate gives, which needs far more memory.
#[test]
fn test_scale_matches_image_crate() {
    let pixels: Vec<u8> = (0..61u32 * 47 * 4)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let picture: ImageBuffer<Rgba<u8>, &[u8]> = ImageBuffer::from_raw(61, 47, &pixels[..]).unwrap();
    for (width, height) in [
        (61, 47),
        (30, 23),
        (7, 5),
        (1, 1),
        (61, 10),
        (13, 47),
        (150, 99),
    ] {
        for (quality, filter) in [
            (FilterQuality::None, FilterType::Nearest),
            (FilterQuality::Low, FilterType::Triangle),
            (FilterQuality::Medium, FilterType::CatmullRom),
            (FilterQuality::High, FilterType::Lanczos3),
        ] {
            let ours = scale_rgba8_image(
                Size2D::new(61, 47),
                &pixels,
                Size2D::new(width, height),
                quality,
            );
            let theirs = resize(&picture, width, height, filter).into_vec();
            assert!(ours == Some(theirs), "{quality:?} to {width}x{height}");
        }
    }
}

/// Clones of a snapshot share its pixels until one of them changes.
#[test]
fn test_snapshot_copies_on_write() {
    let alpha_mode = SnapshotAlphaMode::Transparent {
        premultiplied: true,
    };
    let mut first = Snapshot::from_vec(
        Size2D::new(2, 2),
        SnapshotPixelFormat::RGBA,
        alpha_mode,
        create_rgba8_image(4),
    );
    let address = first.as_raw_bytes().as_ptr();
    first.as_raw_bytes_mut()[0] = 9;
    assert_eq!(
        first.as_raw_bytes().as_ptr(),
        address,
        "nobody shares it yet"
    );

    let mut second = first.clone();
    assert_eq!(second.as_raw_bytes().as_ptr(), address);
    second.transform(alpha_mode, SnapshotPixelFormat::BGRA);
    assert_ne!(second.as_raw_bytes().as_ptr(), address);
    assert_eq!(first.as_raw_bytes()[..4], [9, 0, 0, 255]);
    assert_eq!(second.as_raw_bytes()[..4], [0, 0, 9, 255]);

    let row = first.get_rect(Rect::new((0, 1).into(), Size2D::new(2, 1)));
    assert_eq!(Vec::from(row), [BLUE, YELLOW].concat());
    let pixels = Vec::from(first);
    assert_eq!(pixels.as_ptr(), address, "the last user takes the pixels");
}

/// Writing a snapshot elsewhere in another form is the same as changing it, opaque or not.
#[test]
fn test_transform_into_matches_transform() {
    let forms: Vec<_> = [true, false]
        .into_iter()
        .flat_map(|premultiplied| {
            [
                SnapshotAlphaMode::Transparent { premultiplied },
                SnapshotAlphaMode::AsOpaque { premultiplied },
            ]
        })
        .chain([SnapshotAlphaMode::Opaque])
        .flat_map(|mode| [SnapshotPixelFormat::RGBA, SnapshotPixelFormat::BGRA].map(|f| (mode, f)))
        .collect();
    for lowest_alpha in [255, 254, 0] {
        let pixels: Vec<u8> = (0..200u32 * 200)
            .flat_map(|i| {
                let alpha = (lowest_alpha + i % 3).min(255) as u8;
                [i as u8, (i / 200) as u8, (i * 7) as u8, alpha].map(|value| value.min(alpha))
            })
            .collect();
        for (from_mode, from_format) in &forms {
            for (to_mode, to_format) in &forms {
                let snapshot = Snapshot::from_vec(
                    Size2D::new(200, 200),
                    *from_format,
                    *from_mode,
                    pixels.clone(),
                );
                let mut target = vec![0; pixels.len()];
                snapshot.transform_into(*to_mode, *to_format, &mut target);
                let mut changed = snapshot.clone();
                changed.transform(*to_mode, *to_format);
                assert!(changed.as_raw_bytes() == target);
                assert!(snapshot.as_raw_bytes() == pixels);
                if lowest_alpha == 255 && from_format != to_format {
                    assert_eq!(target[4 * 201], pixels[4 * 201 + 2]);
                }
            }
        }
    }
}

// Added for Sanderling, with the tests below: files that would take more memory than there is.

/// The start of a JPEG file without its pixels.
fn huge_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    jpeg.extend([1; 64]);
    jpeg.extend([0xff, 0xc0, 0, 17, 8]);
    jpeg.extend(height.to_be_bytes());
    jpeg.extend(width.to_be_bytes());
    jpeg.extend([3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    for table in [0, 0x10] {
        jpeg.extend([0xff, 0xc4, 0, 20, table, 1]);
        jpeg.extend([0; 16]);
    }
    jpeg.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
    jpeg.extend([0; 100]);
    jpeg.extend([0xff, 0xd9]);
    jpeg
}

/// Each picture of the animation is as large as the whole, and takes a few bytes.
fn animated_gif(size: u16, frames: usize) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend(size.to_le_bytes());
    gif.extend(size.to_le_bytes());
    gif.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    for _ in 0..frames {
        // A picture of one pixel, which is put on the whole.
        gif.extend([0x21, 0xf9, 4, 0, 1, 0, 0, 0]);
        gif.extend([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
    }
    gif.push(0x3b);
    gif
}

#[test]
fn test_huge_images_are_refused() {
    assert!(load_from_memory(&huge_jpeg(64, 64), CorsStatus::Safe).is_some());
    // One pixel, but the picture on it is large.
    let mut gif = animated_gif(1, 1);
    let at = gif.iter().position(|byte| *byte == 0x2c).unwrap();
    gif[at + 5..at + 9].fill(0xff);
    assert!(load_from_memory(&gif, CorsStatus::Safe).is_none());
    let start = std::time::Instant::now();
    assert!(load_from_memory(&huge_jpeg(65500, 65500), CorsStatus::Safe).is_none());
    assert!(start.elapsed() < std::time::Duration::from_secs(1));

    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&RED, 1, 1, ExtendedColorType::Rgba8)
        .unwrap();
    png[16..20].copy_from_slice(&60_000u32.to_be_bytes());
    png[20..24].copy_from_slice(&60_000u32.to_be_bytes());
    let sum = !png[12..29].iter().fold(!0u32, |sum, byte| {
        (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
            if sum & 1 == 1 { sum >> 1 ^ 0xedb8_8320 } else { sum >> 1 }
        })
    });
    png[29..33].copy_from_slice(&sum.to_be_bytes());
    assert!(load_from_memory(&png, CorsStatus::Safe).is_none());
}

#[test]
fn test_long_animations_are_cut_short() {
    let short = load_from_memory(&animated_gif(1000, 10), CorsStatus::Safe).unwrap();
    assert_eq!(short.frames.len(), 10);
    let long = load_from_memory(&animated_gif(4000, 300), CorsStatus::Safe).unwrap();
    assert!(long.bytes.len() <= 512 << 20, "{}", long.bytes.len());
    assert!(!long.frames.is_empty());
}
