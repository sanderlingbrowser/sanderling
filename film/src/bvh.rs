//! Boxes around boxes, so that a ray only meets the few triangles near its way.

use crate::math::V3;
use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Node {
    pub a_low: [f32; 3],
    pub a: u32,
    pub a_high: [f32; 3],
    pub a_count: u32,
    pub b_low: [f32; 3],
    pub b: u32,
    pub b_high: [f32; 3],
    pub b_count: u32,
}

const NOWHERE: Node = Node {
    a_low: [1e30; 3],
    a: 0,
    a_high: [-1e30; 3],
    a_count: 0,
    b_low: [1e30; 3],
    b: 0,
    b_high: [-1e30; 3],
    b_count: 0,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    pub low: V3,
    pub high: V3,
}

impl Bounds {
    pub const EMPTY: Bounds = Bounds {
        low: V3 {
            x: 1e30,
            y: 1e30,
            z: 1e30,
        },
        high: V3 {
            x: -1e30,
            y: -1e30,
            z: -1e30,
        },
    };
    pub fn add(&mut self, p: V3) {
        self.low = self.low.min(p);
        self.high = self.high.max(p);
    }
    pub fn join(&mut self, o: &Bounds) {
        self.low = self.low.min(o.low);
        self.high = self.high.max(o.high);
    }
    fn surface(&self) -> f32 {
        let d = self.high - self.low;
        if d.x < 0.0 {
            0.0
        } else {
            d.x * d.y + d.y * d.z + d.z * d.x
        }
    }
    fn middle(&self) -> V3 {
        (self.low + self.high) * 0.5
    }
}

const BINS: usize = 16;
/// The shader's stack holds 64, for both levels together.
const MOST_DEEP: u32 = 27;

/// The finished tree, its first node the top. `order` says which box stands where in the leaves.
/// With `single`, a leaf holds one box and is named by it, with the highest bit set.
pub(crate) fn build(boxes: &[Bounds], single: bool) -> (Vec<Node>, Vec<u32>) {
    let mut order: Vec<u32> = (0..boxes.len() as u32).collect();
    if boxes.is_empty() {
        return (vec![NOWHERE], order);
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let split_until = if boxes.len() > 20_000 {
        threads.ilog2() + 1
    } else {
        0
    };
    let mut nodes = Vec::new();
    if boxes.len() == 1 {
        let b = boxes[0];
        nodes.push(Node {
            a_low: b.low.array(),
            a_high: b.high.array(),
            a: if single { 0x8000_0000 } else { 0 },
            a_count: u32::from(!single),
            ..NOWHERE
        });
        return (nodes, order);
    }
    split(boxes, &mut order, 0, single, 0, split_until, &mut nodes);
    (nodes, order)
}

fn around(boxes: &[Bounds], which: &[u32]) -> Bounds {
    let mut b = Bounds::EMPTY;
    which.iter().for_each(|i| b.join(&boxes[*i as usize]));
    b
}

/// Where to cut, after sorting `which` into two halves.
fn cut(boxes: &[Bounds], which: &mut [u32], even: bool) -> usize {
    let mut middles = Bounds::EMPTY;
    which
        .iter()
        .for_each(|i| middles.add(boxes[*i as usize].middle()));
    let size = middles.high - middles.low;
    let mut best = (f32::MAX, 0usize, 0usize);
    if !even {
        for axis in 0..3 {
            let long = size.axis(axis);
            if long <= 1e-12 {
                continue;
            }
            let mut bins = [(Bounds::EMPTY, 0u32); BINS];
            let scale = BINS as f32 / long * 0.9999;
            for i in which.iter() {
                let b = &boxes[*i as usize];
                let at = ((b.middle().axis(axis) - middles.low.axis(axis)) * scale) as usize;
                let bin = &mut bins[at.min(BINS - 1)];
                bin.0.join(b);
                bin.1 += 1;
            }
            let mut right = [0.0f32; BINS];
            let (mut b, mut n) = (Bounds::EMPTY, 0);
            for i in (1..BINS).rev() {
                b.join(&bins[i].0);
                n += bins[i].1;
                right[i] = b.surface() * n as f32;
            }
            let (mut b, mut n) = (Bounds::EMPTY, 0);
            for i in 1..BINS {
                b.join(&bins[i - 1].0);
                n += bins[i - 1].1;
                let cost = b.surface() * n as f32 + right[i];
                if n > 0 && (n as usize) < which.len() && cost < best.0 {
                    best = (cost, axis, i);
                }
            }
        }
    }
    if best.0 < f32::MAX {
        let (_, axis, bin) = best;
        let scale = BINS as f32 / size.axis(axis) * 0.9999;
        let mut at = 0;
        for i in 0..which.len() {
            let m = boxes[which[i] as usize].middle().axis(axis);
            if (((m - middles.low.axis(axis)) * scale) as usize).min(BINS - 1) < bin {
                which.swap(i, at);
                at += 1;
            }
        }
        if at > 0 && at < which.len() {
            return at;
        }
    }
    let axis = (0..3)
        .max_by(|a, b| size.axis(*a).total_cmp(&size.axis(*b)))
        .unwrap_or(0);
    let half = which.len() / 2;
    which.select_nth_unstable_by(half, |a, b| {
        boxes[*a as usize]
            .middle()
            .axis(axis)
            .total_cmp(&boxes[*b as usize].middle().axis(axis))
    });
    half
}

fn split(
    boxes: &[Bounds],
    which: &mut [u32],
    first: u32,
    single: bool,
    deep: u32,
    threads: u32,
    nodes: &mut Vec<Node>,
) {
    let me = nodes.len();
    nodes.push(NOWHERE);
    // Cuts in the middle when it gets deep, so that the shader's stack is always enough.
    let left = 32 - (which.len() as u32).leading_zeros();
    let at = cut(boxes, which, deep + left >= MOST_DEEP);
    let (one, two) = which.split_at_mut(at);
    let (b1, b2) = (around(boxes, one), around(boxes, two));
    let most = if single { 1 } else { 3 };
    let (n1, n2) = (one.len(), two.len());
    let second = first + n1 as u32;
    let leaf = |which: &[u32], first: u32| {
        if single {
            (which[0] | 0x8000_0000, 0)
        } else {
            (first, which.len() as u32)
        }
    };
    let (leaf1, leaf2) = (n1 <= most, n2 <= most);
    let mut node = NOWHERE;
    (node.a_low, node.a_high) = (b1.low.array(), b1.high.array());
    (node.b_low, node.b_high) = (b2.low.array(), b2.high.array());
    if leaf1 {
        (node.a, node.a_count) = leaf(one, first);
    }
    if leaf2 {
        (node.b, node.b_count) = leaf(two, second);
    }
    if threads > 0 && !leaf1 && !leaf2 {
        let (mut left, mut right) = (Vec::new(), Vec::new());
        std::thread::scope(|s| {
            s.spawn(|| split(boxes, one, first, single, deep + 1, threads - 1, &mut left));
            split(
                boxes,
                two,
                second,
                single,
                deep + 1,
                threads - 1,
                &mut right,
            );
        });
        node.a = nodes.len() as u32;
        add(nodes, left);
        node.b = nodes.len() as u32;
        add(nodes, right);
    } else {
        if !leaf1 {
            node.a = nodes.len() as u32;
            split(boxes, one, first, single, deep + 1, 0, nodes);
        }
        if !leaf2 {
            node.b = nodes.len() as u32;
            split(boxes, two, second, single, deep + 1, 0, nodes);
        }
    }
    nodes[me] = node;
}

/// Joins a tree that was built on its own.
fn add(nodes: &mut Vec<Node>, mut more: Vec<Node>) {
    let by = nodes.len() as u32;
    more.iter_mut().for_each(|n| shift(n, by, 0));
    nodes.append(&mut more);
}

/// Moves the names of nodes and of triangles.
pub(crate) fn shift(n: &mut Node, nodes: u32, triangles: u32) {
    for (name, count) in [(&mut n.a, n.a_count), (&mut n.b, n.b_count)] {
        if count > 0 {
            *name += triangles;
        } else if *name & 0x8000_0000 == 0 {
            *name += nodes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{Luck, v3};

    /// Every box is found once, inside its parents, and no way down is deeper than the stack.
    fn check(boxes: &[Bounds], single: bool) {
        let (nodes, order) = build(boxes, single);
        let mut found = vec![0; boxes.len()];
        let mut next = vec![(0u32, 1u32)];
        while let Some((at, deep)) = next.pop() {
            assert!(deep <= 32, "{deep}");
            let n = nodes[at as usize];
            for (low, high, name, count) in [
                (n.a_low, n.a_high, n.a, n.a_count),
                (n.b_low, n.b_high, n.b, n.b_count),
            ] {
                let within: Vec<u32> = match () {
                    _ if low[0] > high[0] => continue,
                    _ if count > 0 => order[name as usize..(name + count) as usize].to_vec(),
                    _ if name & 0x8000_0000 != 0 => vec![name & 0x7fff_ffff],
                    _ => {
                        next.push((name, deep + 1));
                        continue;
                    }
                };
                for i in within {
                    found[i as usize] += 1;
                    let b = boxes[i as usize];
                    assert!((0..3).all(|k| b.low.axis(k) >= low[k] && b.high.axis(k) <= high[k]));
                }
            }
        }
        assert!(found.iter().all(|f| *f == 1));
    }

    #[test]
    fn nothing_gets_lost() {
        let mut luck = Luck::new(1);
        for count in [0, 1, 2, 3, 4, 5, 100, 30_000] {
            let mut boxes: Vec<Bounds> = (0..count)
                .map(|_| {
                    let p = v3(luck.one(), luck.one().powi(9), luck.one());
                    Bounds {
                        low: p,
                        high: p + v3(luck.one(), luck.one(), luck.one()) * 0.02,
                    }
                })
                .collect();
            check(&boxes, false);
            check(&boxes, true);
            // All in one place, and each much smaller than the last.
            boxes.iter_mut().for_each(|b| {
                *b = Bounds {
                    low: V3::ZERO,
                    high: V3::ONE,
                }
            });
            check(&boxes, true);
            for (i, b) in boxes.iter_mut().enumerate() {
                let p = V3::ONE * 0.5f32.powi(i as i32 % 120);
                *b = Bounds { low: p, high: p };
            }
            check(&boxes, true);
        }
    }
}
