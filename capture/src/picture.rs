//! Pictures, and copying them out of the memory of others.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Brightness, then blue and red in turns at half the size, in BT.601 from 16 to 235. (Some
    /// Macs send BT.709.)
    Nv12,
    /// The same with all blue before all red.
    I420,
    /// Four bytes for each pixel. The last is always 255.
    Bgra,
}

/// Rows follow each other without gaps. In odd sizes, the colors of the last column or row belong
/// to one pixel instead of two.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub data: Vec<u8>,
    /// When it was taken, on the clock of [`crate::now`].
    pub time: Duration,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let Self { width, height, .. } = self;
        write!(f, "{:?} {width}x{height} at {:?}", self.layout, self.time)
    }
}

impl Layout {
    /// How many bytes a picture has.
    pub fn size(self, width: u32, height: u32) -> usize {
        let (width, height) = (width as usize, height as usize);
        match self {
            Self::Bgra => width * height * 4,
            Self::Nv12 | Self::I420 => width * height + 2 * width.div_ceil(2) * height.div_ceil(2),
        }
    }
}

/// Copies rows that lie `stride` bytes apart. None if there are fewer bytes than that takes.
pub fn rows(from: &[u8], stride: usize, row: usize, count: usize, to: &mut Vec<u8>) -> Option<()> {
    if row == 0 || count == 0 {
        return Some(());
    }
    if stride < row || from.len() < (stride * (count - 1)).checked_add(row)? {
        return None;
    }
    from.chunks(stride)
        .take(count)
        .for_each(|line| to.extend_from_slice(&line[..row]));
    Some(())
}

/// Two planes, whose rows lie apart.
pub fn nv12(
    bright: (&[u8], usize),
    colors: (&[u8], usize),
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(Layout::Nv12.size(width, height));
    let (width, height) = (width as usize, height as usize);
    rows(bright.0, bright.1, width, height, &mut data)?;
    let (row, count) = (width.div_ceil(2) * 2, height.div_ceil(2));
    rows(colors.0, colors.1, row, count, &mut data)?;
    Some(data)
}

/// Pixels of four bytes, whatever is in the last of them. `swapped` if red comes first.
pub fn bgra(from: &[u8], stride: usize, width: u32, height: u32, swapped: bool) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(Layout::Bgra.size(width, height));
    rows(from, stride, width as usize * 4, height as usize, &mut data)?;
    for pixel in data.chunks_exact_mut(4) {
        if swapped {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(Layout::Bgra.size(3, 3), 36);
        assert_eq!(Layout::Nv12.size(4, 2), 12);
        assert_eq!(Layout::I420.size(3, 3), 9 + 8);
    }

    #[test]
    fn rows_with_gaps() {
        let from = [1, 2, 9, 3, 4, 9, 5, 6];
        let mut data = Vec::new();
        // The last row need not have a gap after it.
        rows(&from, 3, 2, 3, &mut data).unwrap();
        assert_eq!(data, [1, 2, 3, 4, 5, 6]);
        assert!(rows(&from, 3, 2, 4, &mut Vec::new()).is_none());
        assert!(rows(&from, 1, 2, 2, &mut Vec::new()).is_none());
        let data = nv12((&from, 3), (&[7, 8, 9, 10], 3), 2, 1).unwrap();
        assert_eq!(data, [1, 2, 7, 8]);
        assert_eq!(bgra(&[1, 2, 3, 0], 4, 1, 1, true).unwrap(), [3, 2, 1, 255]);
    }
}
