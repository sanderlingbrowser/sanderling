//! The numbers of a model, kept small: most of them take 4 to 8 bits until they are needed.
//!
//! A file starts with `SAND` and 1, then a count, and for each list its name, how many bits a
//! number takes, and how many numbers there are. The numbers follow in the same order.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::numbers::threads;

/// So many numbers share a smallest one and a step.
pub const GROUP: usize = 64;

#[derive(Clone, Copy)]
struct List {
    bits: u8,
    count: usize,
    from: usize,
}

pub struct Weights {
    bytes: Vec<u8>,
    lists: HashMap<String, List>,
}

/// How many bytes so many numbers take.
fn size(bits: u8, count: usize) -> Option<usize> {
    match bits {
        32 | 16 => count.checked_mul(bits as usize / 8),
        // Two small floats and the group itself.
        2..=8 if count.is_multiple_of(GROUP) => {
            (count / GROUP).checked_mul(4 + GROUP * bits as usize / 8)
        },
        _ => None,
    }
}

impl Weights {
    pub fn read(bytes: Vec<u8>) -> Option<Weights> {
        let mut at = 0usize;
        let mut take = |n: usize| {
            let part = bytes.get(at..at.checked_add(n)?)?;
            at += n;
            Some(part)
        };
        if take(5)? != b"SAND\x01" {
            return None;
        }
        let count = u32::from_le_bytes(take(4)?.try_into().ok()?);
        let mut lists = Vec::new();
        for _ in 0..count.min(10_000) {
            let long = take(1)?[0] as usize;
            let name = str::from_utf8(take(long)?).ok()?.to_string();
            let bits = take(1)?[0];
            let count = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            lists.push((name, List { bits, count, from: 0 }));
        }
        for (_, list) in &mut lists {
            list.from = at;
            at = at.checked_add(size(list.bits, list.count)?)?;
        }
        (at == bytes.len()).then(|| Weights { lists: lists.into_iter().collect(), bytes })
    }

    /// Panics for a name that is not there. The files are checked by their hash before.
    pub fn get(&self, name: &str) -> Vec<f32> {
        self.find(name).unwrap_or_else(|| panic!("no {name}"))
    }

    pub fn find(&self, name: &str) -> Option<Vec<f32>> {
        let list = *self.lists.get(name)?;
        let bytes = &self.bytes[list.from..][..size(list.bits, list.count)?];
        let mut out = vec![0.0; list.count];
        match list.bits {
            32 => {
                for (o, b) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *o = f32::from_le_bytes(*b);
                }
            },
            16 => {
                for (o, b) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *o = half(u16::from_le_bytes(*b));
                }
            },
            bits => {
                let one = 4 + GROUP * bits as usize / 8;
                let part = (list.count / GROUP).div_ceil(threads()).max(1);
                std::thread::scope(|s| {
                    for (out, bytes) in
                        out.chunks_mut(part * GROUP).zip(bytes.chunks(part * one))
                    {
                        s.spawn(move || {
                            for (out, bytes) in
                                out.chunks_exact_mut(GROUP).zip(bytes.chunks_exact(one))
                            {
                                open(out, bytes, bits);
                            }
                        });
                    }
                });
            },
        }
        Some(out)
    }
}

fn open(out: &mut [f32], bytes: &[u8], bits: u8) {
    let low = half(u16::from_le_bytes([bytes[0], bytes[1]]));
    let step = half(u16::from_le_bytes([bytes[2], bytes[3]]));
    let bytes = &bytes[4..];
    match bits {
        8 => out.iter_mut().zip(bytes).for_each(|(o, b)| *o = *b as f32 * step + low),
        4 => {
            for (o, b) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
                *o = [(b & 15) as f32 * step + low, (b >> 4) as f32 * step + low];
            }
        },
        _ => {
            let (mut held, mut have) = (0u32, 0);
            let mut bytes = bytes.iter();
            for o in out {
                while have < bits {
                    held |= (*bytes.next().unwrap_or(&0) as u32) << have;
                    have += 8;
                }
                *o = (held & ((1 << bits) - 1)) as f32 * step + low;
                held >>= bits;
                have -= bits;
            }
        },
    }
}

pub fn half(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let (e, m) = (((h >> 10) & 31) as u32, (h & 1023) as u32);
    match e {
        0 => m as f32 * 2f32.powi(-24) * if sign == 0 { 1.0 } else { -1.0 },
        31 => f32::from_bits(sign | 0x7f80_0000 | m << 13),
        _ => f32::from_bits(sign | (e + 112) << 23 | m << 13),
    }
}

/// To the nearest small float.
fn to_half(v: f32) -> u16 {
    let sign = if v.is_sign_negative() { 0x8000 } else { 0 };
    let v = v.abs();
    if v < 2f32.powi(-14) {
        return sign | (v * 2f32.powi(24)).round() as u16;
    }
    if v >= 65520.0 {
        return sign | 0x7bff;
    }
    let bits = v.to_bits() + 0x1000;
    sign | (((bits >> 13) - (112 << 10)) as u16)
}

/// Makes such a file. Each list with its name and how many bits a number may take.
pub fn write(lists: &[(String, u8, Cow<'_, [f32]>)]) -> Vec<u8> {
    let mut out = b"SAND\x01".to_vec();
    out.extend((lists.len() as u32).to_le_bytes());
    for (name, bits, numbers) in lists {
        out.push(name.len() as u8);
        out.extend(name.as_bytes());
        out.push(*bits);
        out.extend((numbers.len() as u32).to_le_bytes());
    }
    for (_, bits, numbers) in lists {
        match bits {
            32 => numbers.iter().for_each(|v| out.extend(v.to_le_bytes())),
            16 => numbers.iter().for_each(|v| out.extend(to_half(*v).to_le_bytes())),
            _ => {
                let part = (numbers.len() / GROUP).div_ceil(threads()).max(1) * GROUP;
                let parts: Vec<Vec<u8>> = std::thread::scope(|s| {
                    let all: Vec<_> = numbers
                        .chunks(part)
                        .map(|n| {
                            s.spawn(|| n.chunks(GROUP).flat_map(|g| press(g, *bits)).collect())
                        })
                        .collect();
                    all.into_iter().map(|t| t.join().unwrap()).collect()
                });
                parts.iter().for_each(|p| out.extend(p));
            },
        }
    }
    out
}

/// Tries a few ranges, as cutting off one far number often makes all others better.
fn press(group: &[f32], bits: u8) -> Vec<u8> {
    let most = ((1u32 << bits) - 1) as f32;
    let (low, high) =
        group.iter().fold((0f32, 0f32), |(a, b), v| (a.min(*v), b.max(*v)));
    let code = |v: f32, low: f32, step: f32| {
        if step == 0.0 { 0.0 } else { ((v - low) / step).round().clamp(0.0, most) }
    };
    let mut best = (f32::MAX, 0, 0);
    for i in 0..12 {
        let share = 1.0 - i as f32 * 0.04;
        let (l, s) = (to_half(low * share), to_half((high - low) * share / most));
        let (lf, sf) = (half(l), half(s));
        let off: f32 = group.iter().map(|v| (code(*v, lf, sf) * sf + lf - v).powi(2)).sum();
        if off < best.0 {
            best = (off, l, s);
        }
    }
    let (_, l, s) = best;
    let mut out = [l.to_le_bytes(), s.to_le_bytes()].concat();
    let (mut held, mut have) = (0u32, 0);
    for v in group {
        held |= (code(*v, half(l), half(s)) as u32) << have;
        have += bits;
        while have >= 8 {
            out.push(held as u8);
            held >>= 8;
            have -= 8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_numbers() {
        let many: Vec<f32> = (0..640).map(|i| (i as f32 * 0.7).sin()).collect();
        let lists: Vec<_> = [(4, 0.08), (5, 0.04), (6, 0.02), (8, 0.005), (16, 0.001), (32, 0.0)]
            .iter()
            .map(|(bits, off)| (format!("n{bits}"), *bits as u8, Cow::Borrowed(&many[..]), *off))
            .collect();
        let file: Vec<_> = lists.iter().map(|l| (l.0.clone(), l.1, l.2.clone())).collect();
        let bytes = write(&file);
        let back = Weights::read(bytes.clone()).unwrap();
        for (name, _, _, off) in &lists {
            for (a, b) in back.get(name).iter().zip(&many) {
                assert!((a - b).abs() <= *off, "{name}: {a} {b}");
            }
        }
        // Cut off anywhere, it is refused and never read beyond its end.
        for cut in [0, 4, 9, 30, bytes.len() / 2, bytes.len() - 1] {
            assert!(Weights::read(bytes[..cut].to_vec()).is_none());
        }
    }
}
