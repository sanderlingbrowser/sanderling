//! What cameras send turned into Nv12, and smaller pictures. macOS does both by itself.

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::Layout;

/// How two pixels that share their colors lie in four bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Brightness, blue, brightness, red. Windows calls it YUY2.
    Yuyv,
    /// Blue, brightness, red, brightness.
    Uyvy,
}

/// Turns such pixels into Nv12. The colors of two rows become one.
pub fn yuv422(
    from: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    order: Order,
) -> Option<Vec<u8>> {
    let (bright, color) = match order {
        Order::Yuyv => (0, 1),
        Order::Uyvy => (1, 0),
    };
    let mut data = Vec::with_capacity(Layout::Nv12.size(width, height));
    let (width, height) = (width as usize, height as usize);
    let row = width.div_ceil(2) * 4;
    if height == 0 || stride < row || from.len() < (stride * (height - 1)).checked_add(row)? {
        return None;
    }
    let line = |at: usize| &from[at * stride..][..row];
    for at in 0..height {
        data.extend(
            line(at)
                .chunks_exact(2)
                .take(width)
                .map(|pair| pair[bright]),
        );
    }
    for at in (0..height).step_by(2) {
        let below = line((at + 1).min(height - 1));
        for (a, b) in line(at).chunks_exact(4).zip(below.chunks_exact(4)) {
            data.extend([
                average(&[a[color], b[color]]),
                average(&[a[color + 2], b[color + 2]]),
            ]);
        }
    }
    Some(data)
}

fn average(values: &[u8]) -> u8 {
    let count = values.len() as u32;
    let sum: u32 = values.iter().map(|value| u32::from(*value)).sum();
    ((sum + count / 2) / count) as u8
}

/// Turns a JPEG file, as cameras send them, into Nv12. None if it is broken or has another size.
pub fn jpeg(from: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let options = DecoderOptions::default()
        .set_max_width(width as usize)
        .set_max_height(height as usize)
        .jpeg_set_out_colorspace(ColorSpace::YCbCr);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(from), options);
    decoder.decode_headers().ok()?;
    let (width, height) = (width as usize, height as usize);
    if decoder.dimensions() != Some((width, height)) {
        return None;
    }
    let pixels = match decoder.input_colorspace()? {
        ColorSpace::Luma => {
            decoder.set_options(options.jpeg_set_out_colorspace(ColorSpace::Luma));
            let bright = decoder.decode().ok()?;
            bright.iter().flat_map(|value| [*value, 128, 128]).collect()
        }
        _ => decoder.decode().ok()?,
    };
    if pixels.len() != width * height * 3 {
        return None;
    }
    // JPEG uses all numbers from 0 to 255, and video does not.
    let shorter = |to: f32, from: f32| -> [u8; 256] {
        std::array::from_fn(|value| (value as f32 * (to - from) / 255.0 + from).round() as u8)
    };
    let (bright, colors) = (shorter(235.0, 16.0), shorter(240.0, 16.0));
    let mut data = Vec::with_capacity(Layout::Nv12.size(width as u32, height as u32));
    data.extend(
        pixels
            .chunks_exact(3)
            .map(|pixel| bright[usize::from(pixel[0])]),
    );
    let row = width * 3;
    for two in pixels.chunks(row * 2) {
        let (above, below) = two.split_at(row);
        let below = if below.is_empty() { above } else { below };
        for (a, b) in above.chunks(6).zip(below.chunks(6)) {
            // The last column may have one pixel.
            let last = a.len() - 3;
            for color in [1, 2] {
                let values = [a[color], a[last + color], b[color], b[last + color]];
                data.push(colors[usize::from(average(&values))]);
            }
        }
    }
    Some(data)
}

/// Makes a Bgra picture smaller. Each new pixel is the average of those that it covers.
pub fn shrink(from: Vec<u8>, size: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    if size == to {
        return from;
    }
    let (width, height) = (size.0 as usize, size.1 as usize);
    let (new_width, new_height) = (to.0 as usize, to.1 as usize);
    let range = |at: usize, old: usize, new: usize| {
        let start = at * old / new;
        (start, ((at + 1) * old / new).max(start + 1))
    };
    let columns: Vec<_> = (0..new_width).map(|x| range(x, width, new_width)).collect();
    let mut data = Vec::with_capacity(new_width * new_height * 4);
    let mut sums = vec![[0u32; 3]; new_width];
    for y in 0..new_height {
        let (top, bottom) = range(y, height, new_height);
        sums.fill([0; 3]);
        for line in from.chunks_exact(width * 4).take(bottom).skip(top) {
            for (sum, (left, right)) in sums.iter_mut().zip(&columns) {
                for pixel in line[left * 4..right * 4].chunks_exact(4) {
                    for color in 0..3 {
                        sum[color] += u32::from(pixel[color]);
                    }
                }
            }
        }
        for (sum, (left, right)) in sums.iter().zip(&columns) {
            let count = ((right - left) * (bottom - top)) as u32;
            data.extend(sum.map(|sum| ((sum + count / 2) / count) as u8));
            data.push(255);
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuy2_pictures() {
        // Two rows of four pixels, with two bytes between the rows.
        let from = [
            10, 100, 20, 200, 30, 50, 40, 60, 0, 0, //
            11, 110, 21, 211, 31, 50, 41, 61, 0, 0,
        ];
        let data = yuv422(&from, 10, 4, 2, Order::Yuyv).unwrap();
        assert_eq!(data[..8], [10, 20, 30, 40, 11, 21, 31, 41]);
        assert_eq!(data[8..], [105, 206, 50, 61]);
        // Odd sizes.
        let data = yuv422(&from, 10, 3, 1, Order::Yuyv).unwrap();
        assert_eq!(data, [10, 20, 30, 100, 200, 50, 60]);
        assert_eq!(data.len(), Layout::Nv12.size(3, 1));
        let swapped: Vec<u8> = from.chunks(2).flat_map(|pair| [pair[1], pair[0]]).collect();
        let other = yuv422(&swapped, 10, 3, 1, Order::Uyvy).unwrap();
        assert_eq!(other, data);
        assert!(yuv422(&from, 10, 4, 3, Order::Yuyv).is_none());
        assert!(yuv422(&from, 10, 6, 1, Order::Yuyv).is_none());
    }

    fn file(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let picture = image::RgbImage::from_fn(width, height, |x, y| image::Rgb(color(x, y)));
        let mut file = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 98)
            .encode_image(&picture)
            .unwrap();
        file
    }

    /// With the numbers that BT.601 gives for these colors.
    fn check_red_and_blue(data: &[u8], width: usize, height: usize) {
        let near = |has: u8, wanted: i32| {
            assert!((i32::from(has) - wanted).abs() <= 3, "{has} for {wanted}")
        };
        near(data[0], 81);
        near(data[width - 1], 41);
        let colors = &data[width * height..];
        near(colors[0], 90);
        near(colors[1], 240);
        near(colors[width.div_ceil(2) * 2 - 2], 240);
        near(colors[width.div_ceil(2) * 2 - 1], 110);
    }

    #[test]
    fn jpeg_pictures() {
        for (width, height) in [(64, 48), (33, 17)] {
            let color = |x, _| if x < 16 { [255, 0, 0] } else { [0, 0, 255] };
            let file = file(width, height, color);
            let data = jpeg(&file, width, height).unwrap();
            assert_eq!(data.len(), Layout::Nv12.size(width, height));
            check_red_and_blue(&data, width as usize, height as usize);
            assert!(jpeg(&file, width + 1, height).is_none());
            assert!(jpeg(&file, width - 1, height).is_none());
        }
        let white = jpeg(&file(16, 16, |_, _| [255; 3]), 16, 16).unwrap();
        assert!(white[..256].iter().all(|value| *value == 235));
        assert!(white[256..].iter().all(|value| *value == 128));
    }

    /// Cameras leave these tables out, as every such picture would have the same.
    #[test]
    fn jpeg_without_tables() {
        let mut file = file(
            32,
            32,
            |x, _| if x < 16 { [255, 0, 0] } else { [0, 0, 255] },
        );
        let mut at = 2;
        let mut removed = 0;
        while file[at + 1] != 0xda {
            let length = 2 + usize::from(u16::from_be_bytes([file[at + 2], file[at + 3]]));
            if file[at + 1] == 0xc4 {
                file.drain(at..at + length);
                removed += 1;
            } else {
                at += length;
            }
        }
        assert!(removed > 0);
        check_red_and_blue(&jpeg(&file, 32, 32).unwrap(), 32, 32);
    }

    #[test]
    fn broken_jpeg() {
        let file = file(64, 64, |x, y| [x as u8 * 3, y as u8 * 3, 7]);
        for end in (0..file.len()).step_by(7) {
            // Some of it may be there. It must only not panic, and have the right size.
            if let Some(data) = jpeg(&file[..end], 64, 64) {
                assert_eq!(data.len(), Layout::Nv12.size(64, 64));
            }
        }
        for at in 0..file.len() {
            let mut file = file.clone();
            file[at] ^= 0x55;
            if let Some(data) = jpeg(&file, 64, 64) {
                assert_eq!(data.len(), Layout::Nv12.size(64, 64));
            }
        }
    }

    #[test]
    fn smaller() {
        let mut from = Vec::new();
        for value in [0u8, 10, 20, 30, 40, 50, 60, 70] {
            from.extend([value, value + 1, 200, 0]);
        }
        let half = shrink(from.clone(), (4, 2), (2, 1));
        assert_eq!(half, [25, 26, 200, 255, 45, 46, 200, 255]);
        assert_eq!(shrink(from.clone(), (4, 2), (3, 2)).len(), 24);
        assert_eq!(shrink(from.clone(), (4, 2), (4, 2)), from);
    }
}
