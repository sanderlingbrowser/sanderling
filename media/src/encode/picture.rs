//! Brings pictures into three planes: brightness, blue, red.

use super::{Layout, RawPicture};

/// The picture must have as many bytes as its size and layout say.
pub fn to_i420(picture: &RawPicture, out: &mut Vec<u8>) {
    let (width, height) = (picture.width as usize, picture.height as usize);
    let half = (width.div_ceil(2), height.div_ceil(2));
    let pixels = &picture.pixels[..];
    out.resize(Layout::I420.size(picture.width, picture.height), 0);
    let (luma, colors) = out.split_at_mut(width * height);
    let (blue, red) = colors.split_at_mut(half.0 * half.1);
    match picture.layout {
        Layout::I420 => {
            luma.copy_from_slice(&pixels[..luma.len()]);
            let (from_blue, from_red) = pixels[luma.len()..].split_at(blue.len());
            blue.copy_from_slice(from_blue);
            red.copy_from_slice(from_red);
        },
        Layout::Nv12 => {
            luma.copy_from_slice(&pixels[..luma.len()]);
            let pairs = pixels[luma.len()..].as_chunks::<2>().0;
            for (pair, (blue, red)) in pairs.iter().zip(blue.iter_mut().zip(red)) {
                [*blue, *red] = *pair;
            }
        },
        Layout::Bgra => {
            let line = width * 4;
            for (from, to) in pixels.chunks_exact(line).zip(luma.chunks_exact_mut(width)) {
                for (pixel, value) in from.as_chunks::<4>().0.iter().zip(to) {
                    *value = brightness(*pixel);
                }
            }
            let rows = blue.chunks_exact_mut(half.0).zip(red.chunks_exact_mut(half.0));
            for (two, (blue, red)) in pixels.chunks(line * 2).zip(rows) {
                // The last line and column count twice if there is no other.
                let (first, second) = two.split_at(line);
                let second = if second.is_empty() { first } else { second };
                let columns = first.chunks(8).zip(second.chunks(8));
                for ((above, below), (blue, red)) in columns.zip(blue.iter_mut().zip(red)) {
                    let next = above.len() - 4;
                    let sum = |color: usize| {
                        i32::from(above[color])
                            + i32::from(above[next + color])
                            + i32::from(below[color])
                            + i32::from(below[next + color])
                    };
                    (*blue, *red) = hue(sum(0), sum(1), sum(2));
                }
            }
        },
    }
}

/// In the way of Rec. 601, which is the only one that VP8 has, and what others assume in calls.
fn brightness([blue, green, red, _]: [u8; 4]) -> u8 {
    let (blue, green, red) = (u32::from(blue), u32::from(green), u32::from(red));
    (((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16) as u8
}

/// Of the sums of four pixels.
fn hue(blue: i32, green: i32, red: i32) -> (u8, u8) {
    let value = |sum: i32| (((sum + 512) >> 10) + 128) as u8;
    (value(112 * blue - 74 * green - 38 * red), value(112 * red - 94 * green - 18 * blue))
}
