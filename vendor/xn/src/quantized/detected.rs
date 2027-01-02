//! Sanderling: what `avx.rs` does for weights of 8 bits, in a program that is built for every x64
//! processor. Whether this one has AVX2 is found out when it runs.

use core::arch::x86_64::*;

use super::k_quants::{BlockQ8_0, QK8_0};
use crate::Result;

/// The standard library asks the processor only once.
pub(super) fn is_there() -> bool {
    is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("f16c")
}

/// Call only if [`is_there`].
pub(super) fn vec_dot_q8_0_q8_0(n: usize, xs: &[BlockQ8_0], ys: &[BlockQ8_0]) -> Result<f32> {
    if !n.is_multiple_of(QK8_0) {
        crate::bail!("vec_dot_q8_0_q8_0: {n} is not divisible by {QK8_0}")
    }
    assert!(is_there());
    // SAFETY: the processor can do this.
    Ok(unsafe { dot::<1, 1>([xs], [ys]) }[0][0])
}

/// As `matmul_q8_0_sgemm` in k_quants.rs. Call only if [`is_there`].
pub(super) fn matmul_q8_0(
    lhs_b: &[BlockQ8_0],
    rhs_t: &[BlockQ8_0],
    dst: &mut [f32],
    m: usize,
    n: usize,
    k: usize,
) -> Result<()> {
    if m == 0 || n == 0 {
        return Ok(());
    }
    let length = k / QK8_0;
    if lhs_b.len() < m * length {
        crate::bail!("matmul_q8_0: lhs too small ({} < {})", lhs_b.len(), m * length)
    }
    if rhs_t.len() < n * length {
        crate::bail!("matmul_q8_0: rhs too small ({} < {})", rhs_t.len(), n * length)
    }
    if dst.len() < m * n {
        crate::bail!("matmul_q8_0: dst too small ({} < {})", dst.len(), m * n)
    }
    assert!(is_there());

    let out = Out(dst.as_mut_ptr());
    crate::threadpool::dispatch_work(m * n * k, |ith, nth| {
        // Each thread has columns of its own. They are taken by four, as most matrices have only
        // one row on the left.
        let share = n.div_ceil(4).div_ceil(nth) * 4;
        let columns = (share * ith).min(n)..(share * (ith + 1)).min(n);
        // SAFETY: the processor can do this, the lengths are checked above, and no other thread
        // writes to these columns.
        unsafe { multiply(lhs_b, rhs_t, &out, m, n, length, columns) };
    });
    Ok(())
}

struct Out(*mut f32);

// SAFETY: the threads write to different places.
unsafe impl Sync for Out {}

/// # Safety
///
/// Needs AVX2, FMA and F16C. `out` has room for `m * n` numbers, and nobody else uses these columns.
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn multiply(
    lhs: &[BlockQ8_0],
    rhs: &[BlockQ8_0],
    out: &Out,
    m: usize,
    n: usize,
    length: usize,
    columns: core::ops::Range<usize>,
) {
    let row = |at: usize| &lhs[at * length..][..length];
    let column = |at: usize| &rhs[at * length..][..length];
    let write = |at_row: usize, at_column: usize, value: f32| {
        debug_assert!(at_row < m && at_column < n);
        // SAFETY: the caller promises that it is inside, and ours.
        unsafe { *out.0.add(at_row * n + at_column) = value };
    };
    let mut j = columns.start;
    while j < columns.end {
        let width = if columns.end - j >= 4 { 4 } else { 1 };
        let mut i = 0;
        while i < m {
            let height = if width == 4 && m - i >= 2 { 2 } else { 1 };
            match (height, width) {
                (2, 4) => {
                    let sums = dot([row(i), row(i + 1)], [0, 1, 2, 3].map(|next| column(j + next)));
                    for (down, sums) in sums.iter().enumerate() {
                        for (right, &sum) in sums.iter().enumerate() {
                            write(i + down, j + right, sum);
                        }
                    }
                }
                (_, 4) => {
                    let [sums] = dot([row(i)], [0, 1, 2, 3].map(|next| column(j + next)));
                    for (right, &sum) in sums.iter().enumerate() {
                        write(i, j + right, sum);
                    }
                }
                _ => write(i, j, dot([row(i)], [column(j)])[0][0]),
            }
            i += height;
        }
        j += width;
    }
}

/// The products of each of some rows with each of some columns.
#[inline]
#[target_feature(enable = "avx2,fma,f16c")]
fn dot<const M: usize, const N: usize>(
    rows: [&[BlockQ8_0]; M],
    columns: [&[BlockQ8_0]; N],
) -> [[f32; N]; M] {
    let length = rows.iter().chain(&columns).map(|blocks| blocks.len()).min().unwrap_or(0);
    let rows = rows.map(|blocks| &blocks[..length]);
    let columns = columns.map(|blocks| &blocks[..length]);
    let ones = _mm256_set1_epi16(1);
    let mut sums = [[_mm256_setzero_ps(); N]; M];
    for at in 0..length {
        for (sums, row) in sums.iter_mut().zip(&rows) {
            let (x, x_scale) = load(&row[at]);
            // The instruction takes numbers without a sign on one side.
            let size = _mm256_sign_epi8(x, x);
            for (sum, column) in sums.iter_mut().zip(&columns) {
                let (y, y_scale) = load(&column[at]);
                let pairs = _mm256_maddubs_epi16(size, _mm256_sign_epi8(y, x));
                let product = _mm256_cvtepi32_ps(_mm256_madd_epi16(ones, pairs));
                *sum = _mm256_fmadd_ps(_mm256_mul_ps(x_scale, y_scale), product, *sum);
            }
        }
    }
    sums.map(|sums| {
        sums.map(|sum| {
            let four = _mm_add_ps(_mm256_extractf128_ps::<1>(sum), _mm256_castps256_ps128(sum));
            let two = _mm_add_ps(four, _mm_movehl_ps(four, four));
            _mm_cvtss_f32(_mm_add_ss(two, _mm_movehdup_ps(two)))
        })
    })
}

/// The numbers of a block, and their scale eight times.
#[inline]
#[target_feature(enable = "avx2,fma,f16c")]
fn load(block: &BlockQ8_0) -> (__m256i, __m256) {
    // SAFETY: there are 32 bytes, and this needs no alignment.
    let numbers = unsafe { _mm256_loadu_si256(block.qs.as_ptr().cast()) };
    let scale = _mm_cvtph_ps(_mm_cvtsi32_si128(block.d.to_bits().into()));
    (numbers, _mm256_broadcastss_ps(scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quantized::k_quants::GgmlType;

    #[test]
    fn same_as_without() {
        if !is_there() {
            return;
        }
        for (m, n, k) in [(1, 1, 32), (1, 7, 64), (2, 4, 96), (3, 9, 512), (5, 13, 32), (1, 512, 512)] {
            let blocks = |count: usize, step: f32| {
                let numbers: Vec<f32> =
                    (0..count * k).map(|at| (at as f32 * step).sin() * 3.0).collect();
                let mut blocks = vec![BlockQ8_0::zeros(); numbers.len() / QK8_0];
                BlockQ8_0::from_float(&numbers, &mut blocks).unwrap();
                blocks
            };
            let (lhs, rhs) = (blocks(m, 0.37), blocks(n, 1.13));
            let mut out = vec![f32::NAN; m * n];
            matmul_q8_0(&lhs, &rhs, &mut out, m, n, k).unwrap();
            let length = k / QK8_0;
            for i in 0..m {
                for j in 0..n {
                    let (x, y) = (&lhs[i * length..][..length], &rhs[j * length..][..length]);
                    let wanted = BlockQ8_0::vec_dot_unopt(k, x, y).unwrap();
                    assert!((out[i * n + j] - wanted).abs() < 1e-3 * (1.0 + wanted.abs()));
                    assert!((vec_dot_q8_0_q8_0(k, x, y).unwrap() - wanted).abs() < 1e-3 * (1.0 + wanted.abs()));
                }
            }
        }
    }
}
