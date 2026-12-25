//! Does loop filtering on webp lossy images
//!
//! Changed for Sanderling: filters a whole edge of 8 or 16 pixels at once instead of one pixel after
//! the other. There are no branches per pixel, so that the compiler can use vector instructions.

/// The pixels along an edge, four rows on each side of it: `p3, p2, p1, p0 | q0, q1, q2, q3`.
type Edge<const N: usize> = [[u8; N]; 8];

/// How strongly an edge is filtered.
#[derive(Clone, Copy)]
pub(crate) struct Strength {
    pub(crate) hev_threshold: u8,
    pub(crate) interior_limit: u8,
    pub(crate) edge_limit: u8,
}

/// Which of the filters of section 15 of the specification to use.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Section 15.2
    Simple,
    /// Section 15.3, between macroblocks
    Macroblock,
    /// Section 15.3, between the subblocks inside a macroblock
    Subblock,
}

#[inline(always)]
fn c(val: i16) -> i16 {
    val.clamp(-128, 127)
}

/// unsigned to signed
#[inline(always)]
fn u2s(val: u8) -> i16 {
    i16::from(val) - 128
}

/// signed to unsigned
#[inline(always)]
fn s2u(val: i16) -> u8 {
    (c(val) + 128) as u8
}

#[inline(always)]
fn diff(val1: u8, val2: u8) -> i16 {
    (i16::from(val1) - i16::from(val2)).abs()
}

#[inline(always)]
fn select(condition: bool, yes: i16, no: i16) -> i16 {
    if condition {
        yes
    } else {
        no
    }
}

#[inline(always)]
fn filter_edge<const N: usize>(kind: Kind, strength: Strength, edge: &mut Edge<N>) {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = edge;
    let edge_limit = i16::from(strength.edge_limit);
    let interior_limit = i16::from(strength.interior_limit);
    let hev_threshold = i16::from(strength.hev_threshold);

    for i in 0..N {
        let mut filter = (diff(p0[i], q0[i]) * 2 + diff(p1[i], q1[i]) / 2) <= edge_limit;
        let mut high_variance = true;
        if kind != Kind::Simple {
            filter = filter
                & (diff(p3[i], p2[i]) <= interior_limit)
                & (diff(p2[i], p1[i]) <= interior_limit)
                & (diff(p1[i], p0[i]) <= interior_limit)
                & (diff(q3[i], q2[i]) <= interior_limit)
                & (diff(q2[i], q1[i]) <= interior_limit)
                & (diff(q1[i], q0[i]) <= interior_limit);
            high_variance =
                (diff(p1[i], p0[i]) > hev_threshold) | (diff(q1[i], q0[i]) > hev_threshold);
        }

        let (s_p2, s_p1, s_p0) = (u2s(p2[i]), u2s(p1[i]), u2s(p0[i]));
        let (s_q0, s_q1, s_q2) = (u2s(q0[i]), u2s(q1[i]), u2s(q2[i]));

        let outer = c(s_p1 - s_q1);
        // Between subblocks, the outer pixels count only where the variance is high.
        let outer = if kind == Kind::Subblock {
            select(high_variance, outer, 0)
        } else {
            outer
        };
        let w = c(outer + 3 * (s_q0 - s_p0));

        // How much to change the pixels next to the edge, and then those further away.
        let mut change_q0 = c(w + 4) >> 3;
        let mut change_p0 = c(w + 3) >> 3;
        let mut change_1 = 0;
        let mut change_2 = 0;
        match kind {
            Kind::Simple => {}
            Kind::Subblock => change_1 = select(high_variance, 0, (change_q0 + 1) >> 1),
            Kind::Macroblock => {
                let wide = (27 * w + 63) >> 7;
                change_q0 = select(high_variance, change_q0, wide);
                change_p0 = select(high_variance, change_p0, wide);
                change_1 = select(high_variance, 0, (18 * w + 63) >> 7);
                change_2 = select(high_variance, 0, (9 * w + 63) >> 7);
            }
        }

        p0[i] = s2u(s_p0 + select(filter, change_p0, 0));
        q0[i] = s2u(s_q0 - select(filter, change_q0, 0));
        if kind != Kind::Simple {
            p1[i] = s2u(s_p1 + select(filter, change_1, 0));
            q1[i] = s2u(s_q1 - select(filter, change_1, 0));
        }
        if kind == Kind::Macroblock {
            p2[i] = s2u(s_p2 + select(filter, change_2, 0));
            q2[i] = s2u(s_q2 - select(filter, change_2, 0));
        }
    }
}

/// A copy of the filter for each kind, so that nothing about it is decided per pixel.
#[inline(always)]
fn filter<const N: usize>(kind: Kind, strength: Strength, edge: &mut Edge<N>) {
    match kind {
        Kind::Simple => filter_edge(Kind::Simple, strength, edge),
        Kind::Macroblock => filter_edge(Kind::Macroblock, strength, edge),
        Kind::Subblock => filter_edge(Kind::Subblock, strength, edge),
    }
}

/// Filters across a horizontal edge that is `N` pixels long. `point` is the first pixel below it.
#[inline(never)]
pub(crate) fn filter_vertical<const N: usize>(
    kind: Kind,
    strength: Strength,
    pixels: &mut [u8],
    point: usize,
    stride: usize,
) {
    let pixels = &mut pixels[point - 4 * stride..];
    let mut edge = [[0; N]; 8];
    for (y, row) in edge.iter_mut().enumerate() {
        row.copy_from_slice(&pixels[y * stride..][..N]);
    }
    filter(kind, strength, &mut edge);
    // The outermost rows never change.
    for (y, row) in edge.iter().enumerate().take(7).skip(1) {
        pixels[y * stride..][..N].copy_from_slice(row);
    }
}

/// Filters across a vertical edge that is `N` pixels long. `point` is the first pixel right of it.
#[inline(never)]
pub(crate) fn filter_horizontal<const N: usize>(
    kind: Kind,
    strength: Strength,
    pixels: &mut [u8],
    point: usize,
    stride: usize,
) {
    let pixels = &mut pixels[point - 4..];
    let mut edge = [[0; N]; 8];
    for block in (0..N).step_by(8) {
        let mut rows = [0; 8];
        for (y, row) in rows.iter_mut().enumerate() {
            *row = u64::from_le_bytes(pixels[(block + y) * stride..][..8].try_into().unwrap());
        }
        for (column, row) in edge.iter_mut().zip(transpose(rows)) {
            column[block..][..8].copy_from_slice(&row.to_le_bytes());
        }
    }
    filter(kind, strength, &mut edge);
    for block in (0..N).step_by(8) {
        let mut columns = [0; 8];
        for (column, row) in columns.iter_mut().zip(&edge) {
            *column = u64::from_le_bytes(row[block..][..8].try_into().unwrap());
        }
        for (y, row) in transpose(columns).iter().enumerate() {
            pixels[(block + y) * stride..][..8].copy_from_slice(&row.to_le_bytes());
        }
    }
}

/// Swaps the rows and columns of 8 x 8 bytes, by swapping ever larger squares.
#[inline(always)]
fn transpose(mut rows: [u64; 8]) -> [u64; 8] {
    #[inline(always)]
    fn swap(rows: &mut [u64; 8], distance: usize, bits: u32, mask: u64) {
        for first in 0..8 {
            if first & distance == 0 {
                let (a, b) = (rows[first], rows[first + distance]);
                rows[first] = (a & mask) | ((b & mask) << bits);
                rows[first + distance] = ((a >> bits) & mask) | (b & !mask);
            }
        }
    }
    swap(&mut rows, 1, 8, 0x00ff_00ff_00ff_00ff);
    swap(&mut rows, 2, 16, 0x0000_ffff_0000_ffff);
    swap(&mut rows, 4, 32, 0x0000_0000_ffff_ffff);
    rows
}
