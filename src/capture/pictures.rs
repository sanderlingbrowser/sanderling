//! Pictures of devices in the form that pages get them: a plane of brightness, then one of colours at
//! half the size, blue and red in turns, as Rec. 601 has them with a limited range.

use sanderling_capture::{Layout, Picture};

/// Turns a picture into what a page gets, in the size `to`. If that has another shape, the edges are
/// cut off. None if there are fewer bytes than the picture should have, or if `to` is larger.
///
/// `out` has [`size`] bytes.
pub fn convert(picture: &Picture, to: (u32, u32), out: &mut [u8]) -> Option<()> {
    let from = (picture.width, picture.height);
    let (width, height) = (from.0 as usize, from.1 as usize);
    let is_whole = picture.data.len() >= picture.layout.size(from.0, from.1);
    if !is_whole || from.0 == 0 || from.1 == 0 || out.len() != size(to) {
        return None;
    }
    if from == to {
        fill(picture, out);
        return Some(());
    }
    if to.0 == 0 || to.1 == 0 || to.0 > from.0 || to.1 > from.1 {
        return None;
    }
    let mut whole = Vec::new();
    let data = match picture.layout {
        Layout::Nv12 => &picture.data,
        _ => {
            whole.resize(size(from), 0);
            fill(picture, &mut whole);
            &whole
        }
    };
    let (bright, colors) = data.split_at(width * height);
    let (out_bright, out_colors) = out.split_at_mut(to.0 as usize * to.1 as usize);
    let part = middle(from, to);
    shrink::<1>(bright, width, part, (to.0 as usize, to.1 as usize), out_bright);
    let half = |length: usize| length.div_ceil(2);
    let part = [part[0] / 2, part[1] / 2, half(part[2]), half(part[3])];
    let to = (half(to.0 as usize), half(to.1 as usize));
    shrink::<2>(colors, half(width), part, to, out_colors);
    Some(())
}

/// How many bytes such a picture has. In odd sizes, the last colours belong to one pixel instead of
/// two.
pub fn size((width, height): (u32, u32)) -> usize {
    Layout::Nv12.size(width, height)
}

fn fill(picture: &Picture, out: &mut [u8]) {
    let (width, height) = (picture.width as usize, picture.height as usize);
    let data = &picture.data[..picture.layout.size(picture.width, picture.height)];
    match picture.layout {
        Layout::Nv12 => out.copy_from_slice(data),
        Layout::I420 => {
            let (bright, colors) = data.split_at(width * height);
            let (blue, red) = colors.split_at(colors.len() / 2);
            let (out_bright, out_colors) = out.split_at_mut(width * height);
            out_bright.copy_from_slice(bright);
            for ((out, blue), red) in out_colors.as_chunks_mut::<2>().0.iter_mut().zip(blue).zip(red) {
                *out = [*blue, *red];
            }
        }
        Layout::Bgra => from_bgra(data, width, height, out),
    }
}

/// The numbers are small enough for the compiler to do many pixels at once.
fn from_bgra(data: &[u8], width: usize, height: usize, out: &mut [u8]) {
    let (bright, colors) = out.split_at_mut(width * height);
    for (row, out) in data.chunks_exact(width * 4).zip(bright.chunks_exact_mut(width)) {
        for (pixel, out) in row.as_chunks::<4>().0.iter().zip(out) {
            let [blue, green, red, _] = pixel.map(u16::from);
            // At most 220 * 255 + 128.
            *out = ((66 * red + 129 * green + 25 * blue + 128) >> 8) as u8 + 16;
        }
    }
    let row = |at: usize| &data[at * width * 4..][..width * 4];
    for (at, out) in colors.chunks_exact_mut(width.div_ceil(2) * 2).enumerate() {
        let (top, bottom) = (row(2 * at), row((2 * at + 1).min(height - 1)));
        let ((top, top_end), (bottom, bottom_end)) = (top.as_chunks::<8>(), bottom.as_chunks::<8>());
        let (out, out_end) = out.split_at_mut(top.len() * 2);
        for ((a, b), out) in top.iter().zip(bottom).zip(out.as_chunks_mut::<2>().0) {
            let sum = |part: usize| {
                i32::from(a[part])
                    + i32::from(a[part + 4])
                    + i32::from(b[part])
                    + i32::from(b[part + 4])
            };
            *out = colors_of(sum(0), sum(1), sum(2));
        }
        if let ([blue, green, red, _], [out_blue, out_red]) = (top_end, out_end) {
            let sum = |top: u8, part: usize| 2 * (i32::from(top) + i32::from(bottom_end[part]));
            [*out_blue, *out_red] = colors_of(sum(*blue, 0), sum(*green, 1), sum(*red, 2));
        }
    }
}

/// Of the sums of four pixels.
#[inline(always)]
fn colors_of(blue: i32, green: i32, red: i32) -> [u8; 2] {
    [
        (((112 * blue - 74 * green - 38 * red + 512) >> 10) + 128) as u8,
        (((112 * red - 94 * green - 18 * blue + 512) >> 10) + 128) as u8,
    ]
}

/// The largest part of a picture in the shape of another one: left, top, width and height. It starts
/// at even places, where the colours do.
fn middle(from: (u32, u32), to: (u32, u32)) -> [usize; 4] {
    let (from_width, from_height) = (u64::from(from.0), u64::from(from.1));
    let (to_width, to_height) = (u64::from(to.0), u64::from(to.1));
    let width = (from_height * to_width / to_height).clamp(to_width, from_width);
    let height = (from_width * to_height / to_width).clamp(to_height, from_height);
    let start = |whole: u64, part: u64| ((whole - part) / 2 & !1) as usize;
    [
        start(from_width, width),
        start(from_height, height),
        width as usize,
        height as usize,
    ]
}

/// Makes a part of a plane smaller. Each value becomes the average of those that it stands for.
fn shrink<const PARTS: usize>(
    from: &[u8],
    from_width: usize,
    [left, top, width, height]: [usize; 4],
    to: (usize, usize),
    out: &mut [u8],
) {
    let range = |at: usize, whole: usize, count: usize| {
        let start = at * whole / count;
        start..((at + 1) * whole / count).max(start + 1)
    };
    let columns: Vec<_> = (0..to.0).map(|x| range(x, width, to.0)).collect();
    let mut sums = vec![[0_u32; PARTS]; to.0];
    for (y, out) in out.chunks_exact_mut(to.0 * PARTS).enumerate() {
        sums.fill([0; PARTS]);
        let rows = range(y, height, to.1);
        for row in rows.clone() {
            let row = &from[((top + row) * from_width + left) * PARTS..][..width * PARTS];
            let (row, _) = row.as_chunks::<PARTS>();
            for (sum, column) in sums.iter_mut().zip(&columns) {
                for value in &row[column.clone()] {
                    for part in 0..PARTS {
                        sum[part] += u32::from(value[part]);
                    }
                }
            }
        }
        let (out, _) = out.as_chunks_mut::<PARTS>();
        for ((out, sum), column) in out.iter_mut().zip(&sums).zip(&columns) {
            let count = (rows.len() * column.len()) as u32;
            *out = sum.map(|sum| ((sum + count / 2) / count) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn picture(width: u32, height: u32, layout: Layout, data: Vec<u8>) -> Picture {
        Picture {
            width,
            height,
            layout,
            data,
            time: Duration::ZERO,
        }
    }

    fn converted(picture: &Picture, to: (u32, u32)) -> Vec<u8> {
        let mut out = vec![0; size(to)];
        convert(picture, to, &mut out).unwrap();
        out
    }

    /// The slow way, straight from the definition.
    fn expected(data: &[u8], width: usize, height: usize) -> Vec<f64> {
        let pixel = |x: usize, y: usize| {
            let at = (y.min(height - 1) * width + x.min(width - 1)) * 4;
            let [blue, green, red] = [0, 1, 2].map(|part| f64::from(data[at + part]) / 255.0);
            let bright = 0.299 * red + 0.587 * green + 0.114 * blue;
            [
                16.0 + 219.0 * bright,
                128.0 + 224.0 * (blue - bright) / 1.772,
                128.0 + 224.0 * (red - bright) / 1.402,
            ]
        };
        let mut all = Vec::new();
        for y in 0..height {
            all.extend((0..width).map(|x| pixel(x, y)[0]));
        }
        for y in (0..height).step_by(2) {
            for x in (0..width).step_by(2) {
                let four = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
                let four = four.map(|(x, y)| pixel(x, y));
                all.extend([1, 2].map(|part| four.iter().map(|one| one[part]).sum::<f64>() / 4.0));
            }
        }
        all
    }

    #[test]
    fn screens() {
        let mut seed = 1_u32;
        for (width, height) in [(1, 1), (2, 2), (3, 3), (17, 5), (64, 7), (33, 32)] {
            let data: Vec<u8> = (0..width * height * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    // The ends of the range are where numbers could run over.
                    match seed >> 16 & 7 {
                        0 => 0,
                        1 => 255,
                        _ => (seed >> 20) as u8,
                    }
                })
                .collect();
            let wanted = expected(&data, width, height);
            let picture = picture(width as u32, height as u32, Layout::Bgra, data);
            let found = converted(&picture, (width as u32, height as u32));
            assert_eq!(found.len(), wanted.len());
            for (at, (found, wanted)) in found.iter().zip(&wanted).enumerate() {
                let off = (f64::from(*found) - wanted).abs();
                assert!(off < 1.6, "{width}x{height}, {at}: {found}, not {wanted}");
            }
        }
    }

    #[test]
    fn planes() {
        let data = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 20, 30, 40, 50, 60, 70, 80];
        let found = converted(&picture(3, 3, Layout::I420, data.clone()), (3, 3));
        assert_eq!(found[..9], data[..9]);
        assert_eq!(found[9..], [10, 50, 20, 60, 30, 70, 40, 80]);
        assert_eq!(converted(&picture(3, 3, Layout::Nv12, data.clone()), (3, 3)), data);
        let short = picture(3, 3, Layout::Nv12, data[1..].to_vec());
        assert!(convert(&short, (3, 3), &mut [0; 17]).is_none());
    }

    #[test]
    fn smaller_and_in_another_shape() {
        // White on the left and black on the right, with other colours for each half.
        let (width, height) = (640, 480);
        let mut data = Vec::new();
        for _ in 0..height {
            data.extend((0..width).map(|x| if x < width / 2 { 235 } else { 16 }));
        }
        for _ in 0..height / 2 {
            data.extend((0..width / 2).flat_map(|x| if x < width / 4 { [90, 100] } else { [150, 160] }));
        }
        let from = picture(width, height, Layout::Nv12, data);
        for (width, height) in [(320, 180), (320, 240), (321, 241), (100, 480), (640, 2), (2, 2), (1, 1)] {
            let found = converted(&from, (width, height));
            let (bright, colors) = found.split_at((width * height) as usize);
            let row = width.div_ceil(2) as usize * 2;
            if width < 2 {
                continue;
            }
            for line in bright.chunks_exact(width as usize) {
                assert_eq!((line[0], line[width as usize - 1]), (235, 16), "{width}x{height}");
            }
            if width >= 4 {
                for line in colors.chunks_exact(row) {
                    assert_eq!((line[0], line[1]), (90, 100));
                    assert_eq!((line[row - 2], line[row - 1]), (150, 160));
                }
            }
        }
        // Never larger.
        assert!(convert(&from, (641, 480), &mut vec![0; size((641, 480))]).is_none());
        assert_eq!(middle((640, 480), (320, 180)), [0, 60, 640, 360]);
        assert_eq!(middle((1920, 1080), (480, 480)), [420, 0, 1080, 1080]);
    }

    /// `cargo test --release --bin sanderling how_fast -- --ignored --nocapture`
    #[test]
    #[ignore = "only prints"]
    fn how_fast() {
        let from = picture(3840, 2160, Layout::Bgra, vec![100; 3840 * 2160 * 4]);
        let mut out = vec![0; size((3840, 2160))];
        let start = std::time::Instant::now();
        for _ in 0..20 {
            convert(&from, (3840, 2160), &mut out).unwrap();
        }
        println!("{:?} for a screen of 3840 x 2160", start.elapsed() / 20);
    }
}
