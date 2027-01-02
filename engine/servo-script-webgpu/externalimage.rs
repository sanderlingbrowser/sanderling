/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the pixels that `copyExternalImageToTexture` writes, in the format of the
//! texture.

use pixels::{Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use servo_base::generic_channel::GenericSharedMemory;
use webgpu_traits::{Extent3d, TexelCopyBufferLayout, TextureFormat};

/// What the page asks for.
pub(crate) struct Wanted {
    /// Where the copied part begins in the picture.
    pub(crate) origin: (u32, u32),
    pub(crate) size: Extent3d,
    pub(crate) flip_y: bool,
    pub(crate) premultiplied: bool,
    pub(crate) display_p3: bool,
}

/// How many bytes a pixel has. None if the standard has no copy to this format.
pub(crate) fn bytes_per_pixel(format: TextureFormat) -> Option<usize> {
    use TextureFormat as F;
    Some(match format {
        F::R8Unorm => 1,
        F::Rg8Unorm | F::R16Float | F::R16Unorm => 2,
        F::Rgba8Unorm |
        F::Rgba8UnormSrgb |
        F::Bgra8Unorm |
        F::Bgra8UnormSrgb |
        F::Rgb10a2Unorm |
        F::Rg11b10Ufloat |
        F::Rg16Float |
        F::Rg16Unorm |
        F::R32Float => 4,
        F::Rgba16Float | F::Rgba16Unorm | F::Rg32Float => 8,
        F::Rgba32Float => 16,
        _ => return None,
    })
}

/// The bytes for the texture and where they are in the memory. `None` if the standard has no copy
/// to this format.
pub(crate) fn pixels_for_texture(
    mut picture: Snapshot,
    format: TextureFormat,
    wanted: &Wanted,
) -> Option<(GenericSharedMemory, TexelCopyBufferLayout)> {
    let bytes_per_pixel = bytes_per_pixel(format)?;
    let size = picture.size();
    let (x, y) = (wanted.origin.0 as usize, wanted.origin.1 as usize);
    let (width, height) = (wanted.size.width as usize, wanted.size.height as usize);
    let is_inside = x + width <= size.width as usize && y + height <= size.height as usize;

    // These are what nearly all pages use. They need no copy of their own.
    let same_bytes = match format {
        TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb => Some(SnapshotPixelFormat::RGBA),
        TextureFormat::Bgra8Unorm | TextureFormat::Bgra8UnormSrgb => Some(SnapshotPixelFormat::BGRA),
        _ => None,
    };
    if let Some(same_bytes) = same_bytes.filter(|_| is_inside && !wanted.display_p3) {
        let alpha_mode = SnapshotAlphaMode::Transparent {
            premultiplied: wanted.premultiplied,
        };
        picture.transform(alpha_mode, same_bytes);
        let row = size.width as usize * 4;
        if !wanted.flip_y {
            let picture = picture.into_shared();
            let layout = TexelCopyBufferLayout {
                offset: (picture.byte_range().start + y * row + x * 4) as u64,
                bytes_per_row: Some(row as u32),
                rows_per_image: None,
            };
            return Some((picture.shared_memory(), layout));
        }
        let bytes = picture.as_raw_bytes();
        let mut flipped = Vec::with_capacity(width * height * 4);
        for line in (y..y + height).rev() {
            let start = line * row + x * 4;
            flipped.extend_from_slice(&bytes[start..start + width * 4]);
        }
        return Some((GenericSharedMemory::from_vec(flipped), rows_of(width * 4)));
    }

    let (is_opaque, was_premultiplied) = match picture.alpha_mode() {
        SnapshotAlphaMode::Opaque => (true, false),
        SnapshotAlphaMode::AsOpaque { premultiplied } => (true, premultiplied),
        SnapshotAlphaMode::Transparent { premultiplied } => (false, premultiplied),
    };
    let is_bgra = picture.format() == SnapshotPixelFormat::BGRA;
    let bytes = picture.as_raw_bytes();
    let mut out = Vec::with_capacity(width * height * bytes_per_pixel);
    for line in 0..height {
        let line = y + if wanted.flip_y { height - 1 - line } else { line };
        for column in x..x + width {
            let start = (line * size.width as usize + column) * 4;
            let pixel = bytes
                .get(start..start + 4)
                .filter(|_| column < size.width as usize)
                .unwrap_or(&[0; 4]);
            let [mut r, g, mut b, mut a] =
                [pixel[0], pixel[1], pixel[2], pixel[3]].map(|value| f32::from(value) / 255.);
            if is_bgra {
                std::mem::swap(&mut r, &mut b);
            }
            let stored_alpha = a;
            if is_opaque {
                a = 1.;
            }
            let mut color = [r, g, b];
            let mut is_premultiplied = was_premultiplied && stored_alpha < 1.;
            if is_premultiplied && (!wanted.premultiplied || wanted.display_p3 || is_opaque) {
                color = color.map(|value| {
                    if stored_alpha > 0. {
                        (value / stored_alpha).min(1.)
                    } else {
                        0.
                    }
                });
                is_premultiplied = false;
            }
            if wanted.display_p3 {
                color = to_display_p3(color);
            }
            if wanted.premultiplied && !is_premultiplied {
                color = color.map(|value| value * a);
            }
            write_pixel(&mut out, format, color, a);
        }
    }
    Some((
        GenericSharedMemory::from_vec(out),
        rows_of(width * bytes_per_pixel),
    ))
}

fn rows_of(bytes: usize) -> TexelCopyBufferLayout {
    TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(bytes as u32),
        rows_per_image: None,
    }
}

fn write_pixel(out: &mut Vec<u8>, format: TextureFormat, [r, g, b]: [f32; 3], a: f32) {
    use TextureFormat as F;
    let to_8 = |value: f32| unorm(value, 8) as u8;
    let to_16 = |value: f32| (unorm(value, 16) as u16).to_le_bytes();
    let to_half = |value: f32| half(value).to_le_bytes();
    match format {
        F::R8Unorm => out.push(to_8(r)),
        F::Rg8Unorm => out.extend([to_8(r), to_8(g)]),
        F::Rgba8Unorm | F::Rgba8UnormSrgb => out.extend([r, g, b, a].map(to_8)),
        F::Bgra8Unorm | F::Bgra8UnormSrgb => out.extend([b, g, r, a].map(to_8)),
        F::R16Unorm => out.extend(to_16(r)),
        F::Rg16Unorm => out.extend([r, g].map(to_16).as_flattened()),
        F::Rgba16Unorm => out.extend([r, g, b, a].map(to_16).as_flattened()),
        F::Rgb10a2Unorm => {
            let packed = unorm(r, 10) | unorm(g, 10) << 10 | unorm(b, 10) << 20 | unorm(a, 2) << 30;
            out.extend(packed.to_le_bytes());
        },
        F::Rg11b10Ufloat => {
            let packed = small_float(r, 6) | small_float(g, 6) << 11 | small_float(b, 5) << 22;
            out.extend(packed.to_le_bytes());
        },
        F::R16Float => out.extend(to_half(r)),
        F::Rg16Float => out.extend([r, g].map(to_half).as_flattened()),
        F::Rgba16Float => out.extend([r, g, b, a].map(to_half).as_flattened()),
        F::R32Float => out.extend(r.to_le_bytes()),
        F::Rg32Float => out.extend([r, g].map(f32::to_le_bytes).as_flattened()),
        F::Rgba32Float => out.extend([r, g, b, a].map(f32::to_le_bytes).as_flattened()),
        _ => unreachable!("bytes_per_pixel has no other formats"),
    }
}

fn unorm(value: f32, bits: u32) -> u32 {
    let most = ((1u32 << bits) - 1) as f32;
    (value.clamp(0., 1.) * most).round() as u32
}

/// A float without a sign, with five bits for the exponent. The value is between 0 and 1 or not
/// far from it.
fn small_float(value: f32, mantissa_bits: u32) -> u32 {
    if value <= 0. {
        return 0;
    }
    // The smallest exponent is -14, with smaller values in the steps of that one.
    let exponent = ((value.to_bits() >> 23) as i32 - 127).max(-14);
    let step = 2f32.powi(exponent - mantissa_bits as i32);
    let steps = (value / step).round_ties_even() as u32;
    // One step too many goes over into the exponent, which is right.
    (((exponent + 14) as u32) << mantissa_bits) + steps
}

fn half(value: f32) -> u16 {
    let sign = if value < 0. { 0x8000 } else { 0 };
    sign | small_float(value.abs(), 10) as u16
}

/// From sRGB. Both have the same curve.
fn to_display_p3(color: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = color.map(|value| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    [
        0.822_461_97 * r + 0.177_538_03 * g,
        0.033_194_2 * r + 0.966_805_8 * g,
        0.017_082_63 * r + 0.072_397_44 * g + 0.910_519_96 * b,
    ]
    .map(|value| {
        if value <= 0.003_130_8 {
            value * 12.92
        } else {
            1.055 * value.powf(1. / 2.4) - 0.055
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{half, small_float, to_display_p3};

    #[test]
    fn floats() {
        for (value, bits) in [
            (0., 0),
            (1., 0x3c00),
            (0.5, 0x3800),
            (-2., 0xc000),
            (1. / 3., 0x3555),
            (0.000_060_975_55, 0x03ff),
            (0.000_061_035_156, 0x0400),
            (0.999_99, 0x3c00),
        ] {
            assert_eq!(half(value), bits, "{value}");
        }
        assert_eq!(small_float(1., 6), 15 << 6);
        assert_eq!(small_float(1., 5), 15 << 5);
    }

    #[test]
    fn white_stays_white() {
        for value in to_display_p3([1.; 3]) {
            assert!((value - 1.).abs() < 1e-5);
        }
    }
}
