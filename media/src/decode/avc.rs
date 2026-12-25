//! What has to be known about H.264 to use a decoder that gives pictures in the order in which
//! they are decoded, which is not the one in which they are shown.

use crate::format::Micros;

/// The kinds of units that are looked for.
pub const START: u8 = 5;
pub const SEQUENCE: u8 = 7;
pub const PICTURES: u8 = 8;

/// The units of a sample, each after its length in so many bytes.
pub fn units(data: &[u8], length: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (size, data) = rest.split_at_checked(length)?;
        let size = size.iter().fold(0usize, |size, byte| size << 8 | usize::from(*byte));
        let (unit, others) = data.split_at(size.min(data.len()));
        rest = others;
        Some(unit)
    })
    .filter(|unit| !unit.is_empty())
}

pub fn kind(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |byte| byte & 0x1f)
}

/// Reads single bits. After the end there are only zeros, and `failed` is set.
struct Bits {
    data: Vec<u8>,
    at: usize,
    failed: bool,
}

impl Bits {
    /// Of a unit, without its first byte and without the bytes that keep it from looking like
    /// a start code.
    fn new(unit: &[u8]) -> Self {
        let mut data = Vec::with_capacity(unit.len());
        let mut zeros = 0;
        for &byte in unit.iter().skip(1) {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            data.push(byte);
        }
        Self { data, at: 0, failed: false }
    }

    fn bit(&mut self) -> bool {
        let Some(byte) = self.data.get(self.at / 8) else {
            self.failed = true;
            return false;
        };
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        bit == 1
    }

    fn bits(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| value << 1 | u32::from(self.bit()))
    }

    /// Exp-Golomb, as the standard calls it. For signed ones too, where only the length counts.
    fn number(&mut self) -> u32 {
        let mut zeros = 0;
        while !self.bit() {
            zeros += 1;
            if zeros > 31 || self.failed {
                self.failed = true;
                return 0;
            }
        }
        (1u32 << zeros) - 1 + self.bits(zeros)
    }

    fn signed(&mut self) -> i32 {
        let number = i64::from(self.number());
        (if number % 2 == 1 { (number + 1) / 2 } else { -(number / 2) }) as i32
    }
}

/// The number that a parameter set has among those of its kind.
pub fn id(unit: &[u8]) -> u32 {
    // Larger ones do not exist, and a few bytes are enough.
    let mut bits = Bits::new(&unit[..unit.len().min(16)]);
    if kind(unit) == SEQUENCE {
        bits.bits(24);
    }
    bits.number()
}

/// How many pictures can come before one that is shown earlier.
pub fn reordered(sequence: &[u8]) -> usize {
    let mut bits = Bits::new(sequence);
    let profile = bits.bits(8);
    let constraints = bits.bits(8);
    let level = bits.bits(8);
    bits.number();
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let format = bits.number();
        if format == 3 {
            bits.bit();
        }
        bits.number();
        bits.number();
        bits.bit();
        if bits.bit() {
            for list in 0..if format == 3 { 12 } else { 8 } {
                if bits.bit() {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if list < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + bits.signed().clamp(-128, 127) + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    bits.number();
    let order = bits.number();
    if order == 0 {
        bits.number();
    } else if order == 1 {
        bits.bit();
        bits.number();
        bits.number();
        for _ in 0..bits.number().min(255) {
            bits.number();
        }
    }
    bits.number();
    bits.bit();
    let width = u64::from(bits.number()) + 1;
    let height = u64::from(bits.number()) + 1;
    let frames_only = bits.bit();
    if !frames_only {
        bits.bit();
    }
    bits.bit();
    if bits.bit() {
        (0..4).for_each(|_| _ = bits.number());
    }
    if bits.failed {
        return 16;
    }
    if order == 2 || profile == 66 {
        return 0;
    }
    if let Some(said) = bits.bit().then(|| said_reordered(&mut bits)).flatten() {
        return said.min(16) as usize;
    }
    // Then it is what fits in the decoder's memory.
    let blocks = match level {
        11 if constraints & 0x10 != 0 && profile != 100 => 396,
        0..=10 => 396,
        11 => 900,
        12..=20 => 2376,
        21 => 4752,
        22..=30 => 8100,
        31 => 18000,
        32 => 20480,
        40 | 41 => 32768,
        42 => 34816,
        50 => 110_400,
        _ => 184_320,
    };
    let size = width * height * if frames_only { 1 } else { 2 };
    (blocks / size).clamp(1, 16) as usize
}

/// What the additional part of a sequence's parameters says about it.
fn said_reordered(bits: &mut Bits) -> Option<u32> {
    if bits.bit() && bits.bits(8) == 255 {
        bits.bits(32);
    }
    if bits.bit() {
        bits.bit();
    }
    if bits.bit() {
        bits.bits(4);
        if bits.bit() {
            bits.bits(24);
        }
    }
    if bits.bit() {
        bits.number();
        bits.number();
    }
    if bits.bit() {
        bits.bits(32);
        bits.bits(32);
        bits.bit();
    }
    let mut buffers = false;
    for _ in 0..2 {
        if bits.bit() {
            buffers = true;
            let count = bits.number().min(31);
            bits.bits(8);
            for _ in 0..=count {
                bits.number();
                bits.number();
                bits.bit();
            }
            bits.bits(20);
        }
    }
    if buffers {
        bits.bit();
    }
    bits.bit();
    if !bits.bit() {
        return None;
    }
    bits.bit();
    (0..4).for_each(|_| _ = bits.number());
    let reordered = bits.number();
    bits.number();
    (!bits.failed).then_some(reordered)
}

/// Puts pictures in the order in which they are shown.
pub struct Order<T> {
    pub depth: usize,
    waiting: Vec<(Micros, T)>,
}

impl<T> Order<T> {
    pub fn new() -> Self {
        Self { depth: 0, waiting: Vec::new() }
    }

    /// Returns those that nothing can come before any more. `first` says that all that were
    /// pushed so far are shown before this one, and all later ones after it.
    pub fn push(&mut self, pts: Micros, picture: T, first: bool) -> Vec<T> {
        let mut ready = if first { self.finish() } else { Vec::new() };
        if first {
            ready.push(picture);
            return ready;
        }
        let at = self.waiting.partition_point(|(other, _)| *other <= pts);
        self.waiting.insert(at, (pts, picture));
        let count = self.waiting.len().saturating_sub(self.depth);
        ready.extend(self.waiting.drain(..count).map(|(_, picture)| picture));
        ready
    }

    pub fn finish(&mut self) -> Vec<T> {
        self.waiting.drain(..).map(|(_, picture)| picture).collect()
    }

    pub fn clear(&mut self) {
        self.waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::decode::avc_sets;
    use crate::demux::{Piece, StreamParser};

    #[test]
    fn order() {
        let mut order = Order::new();
        order.depth = 2;
        let mut shown = Vec::new();
        for (pts, first) in [(0, true), (4, false), (2, false), (1, false), (3, false), (5, true), (7, false), (6, false)] {
            shown.extend(order.push(pts, pts, first));
        }
        assert_eq!(shown, [0, 1, 2, 3, 4, 5]);
        shown.extend(order.finish());
        assert_eq!(shown, (0..8).collect::<Vec<_>>());
        order.push(9, 9, false);
        order.clear();
        assert!(order.finish().is_empty());
    }

    /// With what the file says about itself.
    #[test]
    fn order_of_a_file() {
        let data = include_bytes!("../../tests/files/video.frag.mp4");
        let mut pieces = Vec::new();
        StreamParser::Mp4(Default::default()).push(Bytes::from_static(data), &mut pieces).unwrap();
        let mut order = Order::new();
        let mut shown = Vec::new();
        let mut times = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Start { tracks, .. } => {
                    let (sets, length) = avc_sets(&tracks[0].config).unwrap();
                    assert_eq!(length, 4);
                    assert_eq!(sets.iter().map(|set| kind(set)).collect::<Vec<_>>(), [SEQUENCE, PICTURES]);
                    assert_eq!((id(&sets[0]), id(&sets[1])), (0, 0));
                    order.depth = reordered(&sets[0]);
                    assert!((1..=4).contains(&order.depth), "{}", order.depth);
                },
                Piece::Sample(_, sample) => {
                    let first = units(&sample.data, 4).any(|unit| kind(unit) == START);
                    assert_eq!(first, sample.key);
                    times.push(sample.pts);
                    shown.extend(order.push(sample.pts, sample.pts, first));
                },
            }
        }
        shown.extend(order.finish());
        assert!(!times.is_sorted(), "the file has pictures in another order");
        times.sort();
        assert_eq!(shown, times);
    }

    #[test]
    fn damaged_parameters() {
        let set: Vec<u8> = (0..60).map(|at| (at * 37 % 251) as u8).collect();
        for length in 0..set.len() {
            for byte in [0, 0x67, 0xff] {
                let mut set = set[..length].to_vec();
                set.iter_mut().step_by(3).for_each(|value| *value = byte);
                assert!(reordered(&set) <= 16);
                id(&set);
            }
        }
    }
}
