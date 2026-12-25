//! Conversion between the pixels of pages and those that the graphics card stores.

use glow::*;
use half::f16;
use wgpu::{TextureFormat as F, WriteOnly};

use crate::format::{Format, HALF_FLOAT_OES, Store};
use crate::texture::Unpack;

/// Names for the same memory layout reduced to one.
fn plain(format: u32, ty: u32) -> (u32, u32) {
    let format = match format {
        LUMINANCE | ALPHA => RED,
        LUMINANCE_ALPHA => RG,
        _ => format,
    };
    let ty = if ty == HALF_FLOAT_OES { HALF_FLOAT } else { ty };
    (format, ty)
}

/// Format and type of GL that describe how a stored format lies in memory.
pub fn memory(stored: F) -> Option<(u32, u32)> {
    Some(match stored.remove_srgb_suffix() {
        F::R8Unorm => (RED, UNSIGNED_BYTE),
        F::Rg8Unorm => (RG, UNSIGNED_BYTE),
        F::Rgba8Unorm => (RGBA, UNSIGNED_BYTE),
        F::R8Snorm => (RED, BYTE),
        F::Rg8Snorm => (RG, BYTE),
        F::Rgba8Snorm => (RGBA, BYTE),
        F::R8Uint => (RED_INTEGER, UNSIGNED_BYTE),
        F::Rg8Uint => (RG_INTEGER, UNSIGNED_BYTE),
        F::Rgba8Uint => (RGBA_INTEGER, UNSIGNED_BYTE),
        F::R8Sint => (RED_INTEGER, BYTE),
        F::Rg8Sint => (RG_INTEGER, BYTE),
        F::Rgba8Sint => (RGBA_INTEGER, BYTE),
        F::R16Unorm => (RED, UNSIGNED_SHORT),
        F::Rg16Unorm => (RG, UNSIGNED_SHORT),
        F::Rgba16Unorm => (RGBA, UNSIGNED_SHORT),
        F::R16Snorm => (RED, SHORT),
        F::Rg16Snorm => (RG, SHORT),
        F::Rgba16Snorm => (RGBA, SHORT),
        F::R16Uint => (RED_INTEGER, UNSIGNED_SHORT),
        F::Rg16Uint => (RG_INTEGER, UNSIGNED_SHORT),
        F::Rgba16Uint => (RGBA_INTEGER, UNSIGNED_SHORT),
        F::R16Sint => (RED_INTEGER, SHORT),
        F::Rg16Sint => (RG_INTEGER, SHORT),
        F::Rgba16Sint => (RGBA_INTEGER, SHORT),
        F::R16Float => (RED, HALF_FLOAT),
        F::Rg16Float => (RG, HALF_FLOAT),
        F::Rgba16Float => (RGBA, HALF_FLOAT),
        F::R32Uint => (RED_INTEGER, UNSIGNED_INT),
        F::Rg32Uint => (RG_INTEGER, UNSIGNED_INT),
        F::Rgba32Uint => (RGBA_INTEGER, UNSIGNED_INT),
        F::R32Sint => (RED_INTEGER, INT),
        F::Rg32Sint => (RG_INTEGER, INT),
        F::Rgba32Sint => (RGBA_INTEGER, INT),
        F::R32Float => (RED, FLOAT),
        F::Rg32Float => (RG, FLOAT),
        F::Rgba32Float => (RGBA, FLOAT),
        F::Rgb10a2Unorm => (RGBA, UNSIGNED_INT_2_10_10_10_REV),
        F::Rgb10a2Uint => (RGBA_INTEGER, UNSIGNED_INT_2_10_10_10_REV),
        F::Rg11b10Ufloat => (RGB, UNSIGNED_INT_10F_11F_11F_REV),
        F::Rgb9e5Ufloat => (RGB, UNSIGNED_INT_5_9_9_9_REV),
        F::Depth16Unorm => (DEPTH_COMPONENT, UNSIGNED_SHORT),
        F::Depth32Float => (DEPTH_COMPONENT, FLOAT),
        _ => return None,
    })
}

/// Whether pixels in this format and type lie in memory just as they are stored.
pub fn is_same_memory(stored: F, format: u32, ty: u32) -> bool {
    memory(stored) == Some(plain(format, ty))
}

fn channels(format: u32) -> Option<usize> {
    Some(match format {
        RED | RED_INTEGER | ALPHA | LUMINANCE | DEPTH_COMPONENT => 1,
        RG | RG_INTEGER | LUMINANCE_ALPHA => 2,
        RGB | RGB_INTEGER => 3,
        RGBA | RGBA_INTEGER | BGRA => 4,
        _ => return None,
    })
}

fn is_integer(format: u32) -> bool {
    matches!(
        format,
        RED_INTEGER | RG_INTEGER | RGB_INTEGER | RGBA_INTEGER
    )
}

/// Bytes of one pixel. None if format and type do not belong together.
pub fn pixel_size(format: u32, ty: u32) -> Option<usize> {
    let each = match ty {
        UNSIGNED_BYTE | BYTE => 1,
        UNSIGNED_SHORT | SHORT | HALF_FLOAT | HALF_FLOAT_OES => 2,
        UNSIGNED_INT | INT | FLOAT => 4,
        UNSIGNED_SHORT_5_6_5 => return (format == RGB).then_some(2),
        UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 => return (format == RGBA).then_some(2),
        UNSIGNED_INT_2_10_10_10_REV => {
            return matches!(format, RGBA | RGBA_INTEGER).then_some(4);
        }
        UNSIGNED_INT_10F_11F_11F_REV | UNSIGNED_INT_5_9_9_9_REV => {
            return (format == RGB).then_some(4);
        }
        UNSIGNED_INT_24_8 => return (format == DEPTH_STENCIL).then_some(4),
        FLOAT_32_UNSIGNED_INT_24_8_REV => return (format == DEPTH_STENCIL).then_some(8),
        _ => return None,
    };
    if is_integer(format) && matches!(ty, HALF_FLOAT | HALF_FLOAT_OES | FLOAT) {
        return None;
    }
    Some(channels(format)? * each)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pixel {
    Float([f32; 4]),
    Int([i64; 4]),
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// A float of 5 bits exponent and `mantissa` bits mantissa, without sign.
fn small_float(bits: u32, mantissa: u32) -> f32 {
    f16::from_bits((bits << (10 - mantissa)) as u16).to_f32()
}

fn to_small_float(value: f32, mantissa: u32) -> u32 {
    if value.is_nan() {
        return (0x1F << mantissa) | 1;
    }
    let bits = u32::from(f16::from_f32(value.max(0.0)).to_bits());
    if bits >= 0x7C00 {
        // Too large values become the largest finite one, infinity stays.
        return if value.is_infinite() {
            0x1F << mantissa
        } else {
            (0x1F << mantissa) - 1
        };
    }
    let drop = 10 - mantissa;
    ((bits + (1 << (drop - 1))) >> drop).min((0x1F << mantissa) - 1)
}

/// The algorithm of the OpenGL ES specification, 3.8.3.
fn to_shared_exponent(color: [f32; 3]) -> u32 {
    let color = color.map(|value| if value > 0.0 { value.min(65408.0) } else { 0.0 });
    let largest = color[0].max(color[1]).max(color[2]);
    let log = if largest > 0.0 {
        ((largest.to_bits() >> 23) as i32 - 127).max(-16)
    } else {
        -16
    };
    let mut exponent = log + 16;
    let mut unit = 2f32.powi(exponent - 24);
    if (largest / unit + 0.5).floor() >= 512.0 {
        exponent += 1;
        unit *= 2.0;
    }
    let [r, g, b] = color.map(|value| (value / unit + 0.5).floor() as u32);
    r | g << 9 | b << 18 | (exponent as u32) << 27
}

/// Missing channels become 0, missing alpha 1. `bytes` has to have the size of the pixel.
fn decode(format: u32, ty: u32, bytes: &[u8]) -> Pixel {
    match ty {
        UNSIGNED_SHORT_5_6_5 => {
            let bits = u16_at(bytes, 0);
            return Pixel::Float([
                f32::from(bits >> 11) / 31.0,
                f32::from(bits >> 5 & 63) / 63.0,
                f32::from(bits & 31) / 31.0,
                1.0,
            ]);
        }
        UNSIGNED_SHORT_4_4_4_4 => {
            let bits = u16_at(bytes, 0);
            return Pixel::Float([12, 8, 4, 0].map(|shift| f32::from(bits >> shift & 15) / 15.0));
        }
        UNSIGNED_SHORT_5_5_5_1 => {
            let bits = u16_at(bytes, 0);
            let color = |shift: u16| f32::from(bits >> shift & 31) / 31.0;
            return Pixel::Float([color(11), color(6), color(1), f32::from(bits & 1)]);
        }
        UNSIGNED_INT_2_10_10_10_REV => {
            let bits = u32_at(bytes, 0);
            let parts = [
                bits & 1023,
                bits >> 10 & 1023,
                bits >> 20 & 1023,
                bits >> 30,
            ];
            if format == RGBA_INTEGER {
                return Pixel::Int(parts.map(i64::from));
            }
            let [r, g, b, a] = parts.map(|part| part as f32);
            return Pixel::Float([r / 1023.0, g / 1023.0, b / 1023.0, a / 3.0]);
        }
        UNSIGNED_INT_10F_11F_11F_REV => {
            let bits = u32_at(bytes, 0);
            return Pixel::Float([
                small_float(bits & 2047, 6),
                small_float(bits >> 11 & 2047, 6),
                small_float(bits >> 22, 5),
                1.0,
            ]);
        }
        UNSIGNED_INT_5_9_9_9_REV => {
            let bits = u32_at(bytes, 0);
            let unit = 2f32.powi((bits >> 27) as i32 - 24);
            let color = |shift: u32| (bits >> shift & 511) as f32 * unit;
            return Pixel::Float([color(0), color(9), color(18), 1.0]);
        }
        _ => {}
    }
    let count = channels(format).unwrap_or(0);
    if is_integer(format) {
        let mut all = [0, 0, 0, 1];
        for (at, value) in all.iter_mut().enumerate().take(count) {
            *value = match ty {
                BYTE => i64::from(bytes[at] as i8),
                UNSIGNED_SHORT => i64::from(u16_at(bytes, at * 2)),
                SHORT => i64::from(u16_at(bytes, at * 2) as i16),
                UNSIGNED_INT => i64::from(u32_at(bytes, at * 4)),
                INT => i64::from(u32_at(bytes, at * 4) as i32),
                _ => i64::from(bytes[at]),
            };
        }
        return Pixel::Int(all);
    }
    let mut all = [0.0, 0.0, 0.0, 1.0];
    for (at, value) in all.iter_mut().enumerate().take(count) {
        *value = match ty {
            BYTE => (f32::from(bytes[at] as i8) / 127.0).max(-1.0),
            UNSIGNED_SHORT => f32::from(u16_at(bytes, at * 2)) / 65535.0,
            SHORT => (f32::from(u16_at(bytes, at * 2) as i16) / 32767.0).max(-1.0),
            UNSIGNED_INT => (f64::from(u32_at(bytes, at * 4)) / f64::from(u32::MAX)) as f32,
            HALF_FLOAT | HALF_FLOAT_OES => f16::from_bits(u16_at(bytes, at * 2)).to_f32(),
            FLOAT => f32::from_bits(u32_at(bytes, at * 4)),
            _ => f32::from(bytes[at]) / 255.0,
        };
    }
    if format == BGRA {
        all.swap(0, 2);
    }
    Pixel::Float(all)
}

/// Returns the pixel in the first bytes. Kinds that do not fit give zeros.
fn encode(format: u32, ty: u32, pixel: Pixel) -> [u8; 16] {
    let mut bytes = [0; 16];
    let mut put = |at: usize, data: &[u8]| bytes[at..at + data.len()].copy_from_slice(data);
    let unit = |value: f32, most: f32| (value.clamp(0.0, 1.0) * most).round();
    match (is_integer(format), pixel) {
        (true, Pixel::Int(all)) => {
            if ty == UNSIGNED_INT_2_10_10_10_REV {
                let [r, g, b] = [all[0], all[1], all[2]].map(|v| v.clamp(0, 1023) as u32);
                let bits = r | g << 10 | b << 20 | (all[3].clamp(0, 3) as u32) << 30;
                put(0, &bits.to_le_bytes());
                return bytes;
            }
            for (at, value) in all
                .into_iter()
                .enumerate()
                .take(channels(format).unwrap_or(0))
            {
                match ty {
                    BYTE => put(at, &(value.clamp(-128, 127) as i8).to_le_bytes()),
                    UNSIGNED_SHORT => {
                        put(at * 2, &(value.clamp(0, 0xFFFF) as u16).to_le_bytes());
                    }
                    SHORT => put(at * 2, &(value.clamp(-0x8000, 0x7FFF) as i16).to_le_bytes()),
                    UNSIGNED_INT => put(
                        at * 4,
                        &(value.clamp(0, i64::from(u32::MAX)) as u32).to_le_bytes(),
                    ),
                    INT => put(
                        at * 4,
                        &(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
                            .to_le_bytes(),
                    ),
                    _ => put(at, &[value.clamp(0, 255) as u8]),
                }
            }
        }
        (false, Pixel::Float(mut all)) => {
            if format == BGRA {
                all.swap(0, 2);
            }
            let [r, g, b, a] = all;
            let short = |value: f32, most: f32| unit(value, most) as u16;
            match ty {
                UNSIGNED_SHORT_5_6_5 => {
                    let bits = short(r, 31.0) << 11 | short(g, 63.0) << 5 | short(b, 31.0);
                    put(0, &bits.to_le_bytes());
                }
                UNSIGNED_SHORT_4_4_4_4 => {
                    let [r, g, b, a] = all.map(|value| short(value, 15.0));
                    put(0, &(r << 12 | g << 8 | b << 4 | a).to_le_bytes());
                }
                UNSIGNED_SHORT_5_5_5_1 => {
                    let [r, g, b] = [r, g, b].map(|value| short(value, 31.0));
                    let bits = r << 11 | g << 6 | b << 1 | short(a, 1.0);
                    put(0, &bits.to_le_bytes());
                }
                UNSIGNED_INT_2_10_10_10_REV => {
                    let [r, g, b] = [r, g, b].map(|value| unit(value, 1023.0) as u32);
                    let bits = r | g << 10 | b << 20 | (unit(a, 3.0) as u32) << 30;
                    put(0, &bits.to_le_bytes());
                }
                UNSIGNED_INT_10F_11F_11F_REV => {
                    let bits = to_small_float(r, 6)
                        | to_small_float(g, 6) << 11
                        | to_small_float(b, 5) << 22;
                    put(0, &bits.to_le_bytes());
                }
                UNSIGNED_INT_5_9_9_9_REV => {
                    put(0, &to_shared_exponent([r, g, b]).to_le_bytes());
                }
                _ => {
                    let count = channels(format).unwrap_or(0);
                    for (at, value) in all.into_iter().enumerate().take(count) {
                        match ty {
                            BYTE => {
                                let value = (value.clamp(-1.0, 1.0) * 127.0).round() as i8;
                                put(at, &value.to_le_bytes());
                            }
                            UNSIGNED_SHORT => {
                                put(at * 2, &short(value, 65535.0).to_le_bytes());
                            }
                            SHORT => {
                                let value = (value.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                                put(at * 2, &value.to_le_bytes());
                            }
                            HALF_FLOAT | HALF_FLOAT_OES => {
                                put(at * 2, &f16::from_f32(value).to_le_bytes());
                            }
                            FLOAT => put(at * 4, &value.to_le_bytes()),
                            _ => put(at, &[unit(value, 255.0) as u8]),
                        }
                    }
                }
            }
        }
        _ => {}
    }
    bytes
}

/// How rows of pixels of a page become rows of the stored format.
#[derive(Clone, Copy)]
pub struct Conversion {
    /// Bytes of a pixel of the page.
    pub from: usize,
    /// Bytes of a stored pixel.
    pub to: usize,
    how: How,
}

#[derive(Clone, Copy)]
enum How {
    Copy,
    Rgb8,
    Rgb16([u8; 2]),
    Rgb32([u8; 4]),
    Bgra8,
    Rgb565,
    Rgba4444,
    Rgba5551,
    /// Floats to half floats.
    Halves,
    RgbHalves,
    /// Any other: format and type before, how channels are stored, format and type after.
    Slow((u32, u32), Store, (u32, u32)),
}

impl Conversion {
    /// None if the page may not fill this format with such data. Depth goes another way, except
    /// for 16 bits.
    pub fn new(target: &Format, format: u32, ty: u32) -> Option<Self> {
        let from = pixel_size(format, ty)?;
        let after = memory(target.wgpu)?;
        let to = pixel_size(after.0, after.1)?;
        let before = plain(format, ty);
        if (before.0 == DEPTH_COMPONENT || after.0 == DEPTH_COMPONENT) && before != after {
            return None;
        }
        if is_integer(before.0) != is_integer(after.0) || before.0 == DEPTH_STENCIL {
            return None;
        }
        let how = if before == after {
            How::Copy
        } else {
            match (before, target.store, after) {
                ((RGB, UNSIGNED_BYTE), Store::Rgb, (RGBA, UNSIGNED_BYTE)) => How::Rgb8,
                ((RGB, HALF_FLOAT), Store::Rgb, (RGBA, HALF_FLOAT)) => {
                    How::Rgb16(f16::ONE.to_le_bytes())
                }
                ((RGB, UNSIGNED_SHORT), Store::Rgb, (RGBA, UNSIGNED_SHORT)) => {
                    How::Rgb16([0xFF; 2])
                }
                ((RGB, FLOAT), Store::Rgb, (RGBA, FLOAT)) => How::Rgb32(1f32.to_le_bytes()),
                ((BGRA, UNSIGNED_BYTE), _, (RGBA, UNSIGNED_BYTE)) => How::Bgra8,
                ((RGB, UNSIGNED_SHORT_5_6_5), _, (RGBA, UNSIGNED_BYTE)) => How::Rgb565,
                ((RGBA, UNSIGNED_SHORT_4_4_4_4), _, (RGBA, UNSIGNED_BYTE)) => How::Rgba4444,
                ((RGBA, UNSIGNED_SHORT_5_5_5_1), _, (RGBA, UNSIGNED_BYTE)) => How::Rgba5551,
                ((RGB, FLOAT), Store::Rgb, (RGBA, HALF_FLOAT)) => How::RgbHalves,
                ((a, FLOAT), _, (b, HALF_FLOAT)) if a == b => How::Halves,
                _ => How::Slow(before, target.store, after),
            }
        };
        Some(Self { from, to, how })
    }

    /// For blocks of compressed formats.
    pub fn blocks(bytes: usize) -> Self {
        Self {
            from: bytes,
            to: bytes,
            how: How::Copy,
        }
    }

    pub fn is_copy(&self) -> bool {
        matches!(self.how, How::Copy)
    }

    /// Both have to hold the same number of whole pixels.
    pub fn row(&self, from: &[u8], mut to: WriteOnly<[u8]>) {
        match self.how {
            How::Copy => to.copy_from_slice(from),
            How::Rgb8 => map(from, to, |[r, g, b]: [u8; 3]| [r, g, b, 255]),
            How::Rgb16([x, y]) => map(from, to, |[a, b, c, d, e, f]: [u8; 6]| {
                [a, b, c, d, e, f, x, y]
            }),
            How::Rgb32(one) => map(from, to, |pixel: [u8; 12]| {
                let mut all = [0; 16];
                all[..12].copy_from_slice(&pixel);
                all[12..].copy_from_slice(&one);
                all
            }),
            How::Bgra8 => map(from, to, |[b, g, r, a]: [u8; 4]| [r, g, b, a]),
            How::Rgb565 => map(from, to, |pixel: [u8; 2]| {
                let bits = u32::from(u16::from_le_bytes(pixel));
                let (r, g, b) = (bits >> 11, bits >> 5 & 63, bits & 31);
                (wide5(r) | (g << 2 | g >> 4) << 8 | wide5(b) << 16 | 0xFF00_0000).to_le_bytes()
            }),
            How::Rgba4444 => map(from, to, |pixel: [u8; 2]| {
                let bits = u32::from(u16::from_le_bytes(pixel));
                let four = bits >> 12 | bits & 0xF00 | (bits & 0xF0) << 12 | (bits & 0xF) << 24;
                (four * 17).to_le_bytes()
            }),
            How::Rgba5551 => map(from, to, |pixel: [u8; 2]| {
                let bits = u32::from(u16::from_le_bytes(pixel));
                let (r, g, b) = (bits >> 11, bits >> 6 & 31, bits >> 1 & 31);
                (wide5(r) | wide5(g) << 8 | wide5(b) << 16 | ((bits & 1) * 255) << 24).to_le_bytes()
            }),
            How::Halves => map(from, to, |value: [u8; 4]| {
                f16::from_f32(f32::from_le_bytes(value)).to_le_bytes()
            }),
            How::RgbHalves => map(from, to, |pixel: [u8; 12]| {
                let half = |at| f16::from_f32(f32::from_bits(u32_at(&pixel, at))).to_le_bytes();
                let ([a, b], [c, d], [e, f]) = (half(0), half(4), half(8));
                let [x, y] = f16::ONE.to_le_bytes();
                [a, b, c, d, e, f, x, y]
            }),
            How::Slow(before, store, after) => {
                for (at, pixel) in from.chunks_exact(self.from).enumerate() {
                    let pixel = decode(before.0, before.1, pixel);
                    let pixel = match (store, pixel) {
                        (Store::WideLuminance, Pixel::Float([l, ..])) => {
                            Pixel::Float([l, l, l, 1.0])
                        }
                        (Store::WideAlpha, Pixel::Float([a, ..])) => {
                            Pixel::Float([0.0, 0.0, 0.0, a])
                        }
                        (Store::WideLuminanceAlpha, Pixel::Float([l, a, ..])) => {
                            Pixel::Float([l, l, l, a])
                        }
                        (_, pixel) => pixel,
                    };
                    let bytes = encode(after.0, after.1, pixel);
                    to.slice(at * self.to..(at + 1) * self.to)
                        .copy_from_slice(&bytes[..self.to]);
                }
            }
        }
    }
}

fn wide5(bits: u32) -> u32 {
    bits << 3 | bits >> 2
}

fn map<const FROM: usize, const TO: usize>(
    from: &[u8],
    to: WriteOnly<[u8]>,
    convert: impl Fn([u8; FROM]) -> [u8; TO],
) {
    for (from, to) in from.as_chunks().0.iter().zip(to.into_chunks().0) {
        to.write(convert(*from));
    }
}

/// Stored rows to what glReadPixels asks for. False if there is no such conversion.
pub fn read_row(stored: F, from: &[u8], format: u32, ty: u32, to: &mut [u8]) -> bool {
    let (Some(before), Some(size)) = (memory(stored), pixel_size(format, ty)) else {
        return false;
    };
    let after = plain(format, ty);
    if before == after {
        to.copy_from_slice(from);
        return true;
    }
    let Some(before_size) = pixel_size(before.0, before.1) else {
        return false;
    };
    if is_integer(before.0) != is_integer(after.0) || after.0 == DEPTH_STENCIL {
        return false;
    }
    for (from, to) in from
        .chunks_exact(before_size)
        .zip(to.chunks_exact_mut(size))
    {
        let mut pixel = decode(before.0, before.1, from);
        if let (ALPHA, Pixel::Float(all)) = (format, &mut pixel) {
            all[0] = all[3];
        }
        to.copy_from_slice(&encode(after.0, after.1, pixel)[..size]);
    }
    true
}

/// Where the rows of a page's picture are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub start: u64,
    pub row: u64,
    pub image: u64,
    /// Bytes that have to be there, counted from 0.
    pub end: u64,
}

impl Layout {
    /// None if it overflows. The size must not contain zeros.
    pub fn new(unpack: &Unpack, size: [u32; 3], pixel: usize) -> Option<Self> {
        let [width, height, depth] = size.map(u64::from);
        let pixel = pixel as u64;
        let or = |value: u32, other: u64| if value == 0 { other } else { u64::from(value) };
        let row = (or(unpack.row_length, width) * pixel)
            .checked_next_multiple_of(u64::from(unpack.alignment.max(1)))?;
        let image = row.checked_mul(or(unpack.image_height, height))?;
        let start = image
            .checked_mul(unpack.skip_images.into())?
            .checked_add(row.checked_mul(unpack.skip_rows.into())?)?
            .checked_add(pixel * u64::from(unpack.skip_pixels))?;
        let end = start
            .checked_add(image.checked_mul(depth - 1)?)?
            .checked_add(row.checked_mul(height - 1)?)?
            .checked_add(width * pixel)?;
        Some(Self {
            start,
            row,
            image,
            end,
        })
    }
}

/// Depth and stencil of a page's row, for the way through a shader.
pub fn depth_and_stencil(ty: u32, pixel: &[u8]) -> (f32, u8) {
    match ty {
        UNSIGNED_SHORT => (f32::from(u16_at(pixel, 0)) / 65535.0, 0),
        UNSIGNED_INT => (
            (f64::from(u32_at(pixel, 0)) / f64::from(u32::MAX)) as f32,
            0,
        ),
        UNSIGNED_INT_24_8 => {
            let bits = u32_at(pixel, 0);
            ((bits >> 8) as f32 / 16_777_215.0, bits as u8)
        }
        FLOAT_32_UNSIGNED_INT_24_8_REV => (f32::from_bits(u32_at(pixel, 0)), pixel[4]),
        _ => (f32::from_bits(u32_at(pixel, 0)), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_survive_a_round_trip() {
        for (format, ty) in [
            (RGB, UNSIGNED_SHORT_5_6_5),
            (RGBA, UNSIGNED_SHORT_4_4_4_4),
            (RGBA, UNSIGNED_SHORT_5_5_5_1),
        ] {
            for bits in 0..=u16::MAX {
                let bytes = bits.to_le_bytes();
                let back = encode(format, ty, decode(format, ty, &bytes));
                assert_eq!(back[..2], bytes);
            }
        }
        for bits in (0..=u32::MAX).step_by(65_521) {
            let bytes = bits.to_le_bytes();
            for (format, ty) in [
                (RGBA, UNSIGNED_BYTE),
                (RGBA_INTEGER, BYTE),
                (RG, UNSIGNED_SHORT),
                (RGBA, UNSIGNED_INT_2_10_10_10_REV),
                (RGBA_INTEGER, UNSIGNED_INT_2_10_10_10_REV),
                (RED_INTEGER, INT),
            ] {
                assert_eq!(encode(format, ty, decode(format, ty, &bytes))[..4], bytes);
            }
            // Several encodings can mean the same colour here.
            for ty in [UNSIGNED_INT_5_9_9_9_REV, UNSIGNED_INT_10F_11F_11F_REV] {
                let pixel = decode(RGB, ty, &bytes);
                let Pixel::Float(all) = pixel else {
                    unreachable!()
                };
                if all.iter().all(|value| value.is_finite()) {
                    assert_eq!(decode(RGB, ty, &encode(RGB, ty, pixel)), pixel, "{bits:x}");
                }
            }
        }
    }

    #[test]
    fn fast_conversions_equal_the_slow_one() {
        for (format, ty, how) in [
            (RGB, UNSIGNED_SHORT_5_6_5, How::Rgb565),
            (RGBA, UNSIGNED_SHORT_4_4_4_4, How::Rgba4444),
            (RGBA, UNSIGNED_SHORT_5_5_5_1, How::Rgba5551),
        ] {
            let conversion = Conversion {
                from: 2,
                to: 4,
                how,
            };
            for bits in 0..=u16::MAX {
                let bytes = bits.to_le_bytes();
                let mut fast = [0; 4];
                conversion.row(&bytes, WriteOnly::from_mut(&mut fast[..]));
                let slow = encode(RGBA, UNSIGNED_BYTE, decode(format, ty, &bytes));
                for (a, b) in fast.iter().zip(slow) {
                    assert!(a.abs_diff(b) <= 1, "{bits:x} {fast:?} {slow:?}");
                }
            }
        }
    }

    #[test]
    fn layouts_do_not_overflow() {
        let unpack = Unpack {
            alignment: 8,
            row_length: u32::MAX,
            image_height: u32::MAX,
            skip_pixels: u32::MAX,
            skip_rows: u32::MAX,
            skip_images: u32::MAX,
        };
        assert_eq!(Layout::new(&unpack, [u32::MAX; 3], 16), None);
        let layout = Layout::new(&Unpack::default(), [3, 2, 1], 3).unwrap();
        assert_eq!((layout.row, layout.end), (12, 21));
    }
}
