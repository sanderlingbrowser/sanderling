//! Makes pictures smaller for recordings.

use crate::capture::Shot;

/// The largest size with the same shape that fits, never larger than it is. Both sides are even,
/// as films need that.
pub(crate) fn size(from: (u32, u32), most: (u32, u32)) -> (u32, u32) {
    let (width, height) = (f64::from(from.0.max(1)), f64::from(from.1.max(1)));
    let scale = (f64::from(most.0) / width).min(f64::from(most.1) / height).min(1.0);
    let even = |length: f64| ((length * scale).round() as u32 & !1).max(2);
    (even(width), even(height))
}

/// Writes this picture in another size to `out`, which has four bytes for each pixel. Each new
/// pixel is the middle of those that it takes the place of.
pub(crate) fn write(shot: &Shot, (width, height): (u32, u32), out: &mut [u8]) {
    let (from_width, from_height) = (shot.width as usize, shot.height as usize);
    let (width, height) = (width as usize, height as usize);
    if from_width == 0 || from_height == 0 || shot.data.len() < from_width * from_height * 4 {
        return out.fill(0);
    }
    if width == from_width && height <= from_height && height + 1 >= from_height {
        return out.copy_from_slice(&shot.data[..out.len()]);
    }
    let edge = |at: usize, to: usize, from: usize| (at * from / to).min(from - 1);
    let columns: Vec<_> = (0..width)
        .map(|x| {
            let start = edge(x, width, from_width);
            (start, ((x + 1) * from_width / width).clamp(start + 1, from_width))
        })
        .collect();
    for (y, row) in out.chunks_exact_mut(width * 4).enumerate().take(height) {
        let top = edge(y, height, from_height);
        let bottom = ((y + 1) * from_height / height).clamp(top + 1, from_height);
        for ((left, right), pixel) in columns.iter().zip(row.chunks_exact_mut(4)) {
            let mut sums = [0u32; 3];
            for y in top..bottom {
                let row = &shot.data[(y * from_width + left) * 4..(y * from_width + right) * 4];
                for from in row.chunks_exact(4) {
                    for (sum, part) in sums.iter_mut().zip(from) {
                        *sum += u32::from(*part);
                    }
                }
            }
            let count = ((bottom - top) * (right - left)) as u32;
            for (part, sum) in pixel.iter_mut().zip(sums) {
                *part = ((sum + count / 2) / count) as u8;
            }
            pixel[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(size((1001, 701), (1920, 1080)), (1000, 700));
        assert_eq!(size((1000, 2000), (1920, 1080)), (540, 1080));
        assert_eq!(size((1, 1), (1920, 1080)), (2, 2));
    }

    #[test]
    fn halves() {
        let data = [[0, 0, 100, 255], [100, 0, 100, 255], [0, 0, 100, 255], [100, 0, 100, 255]];
        let shot = Shot { width: 4, height: 4, data: data.repeat(4).concat().into() };
        let mut out = vec![9; 16];
        write(&shot, (2, 2), &mut out);
        assert_eq!(out, [50, 0, 100, 255].repeat(4));
        let mut out = vec![9; 8 * 8 * 4];
        write(&shot, (8, 8), &mut out);
        assert_eq!(&out[..12], [0, 0, 100, 255, 0, 0, 100, 255, 100, 0, 100, 255]);
    }
}
