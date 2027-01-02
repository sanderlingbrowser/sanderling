//! The few kinds of sums that the models are made of.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use matrixmultiply::sgemm;

use crate::weights::Weights;

/// Somebody waits for this, so it takes most processors, but never all of a large machine.
pub fn threads() -> usize {
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| std::thread::available_parallelism().map_or(2, |n| n.get()).min(8))
}

/// Somebody does not want the figure any more.
pub struct Stopped;

/// A model at work: its numbers, and the sign to stop.
pub struct Model<'a> {
    pub weights: &'a Weights,
    pub stop: &'a AtomicBool,
}

impl Model<'_> {
    pub fn get(&self, name: &str) -> Vec<f32> {
        self.weights.get(name)
    }

    pub fn go_on(&self) -> Result<(), Stopped> {
        if self.stop.load(Ordering::Relaxed) { Err(Stopped) } else { Ok(()) }
    }

    /// Rows of `wide` numbers times the matrix, plus the bias if there is one.
    pub fn linear(&self, name: &str, x: &[f32], wide: usize) -> Vec<f32> {
        let matrix = self.get(&format!("{name}.weight"));
        let (rows, out) = (x.len() / wide, matrix.len() / wide);
        let mut y = vec![0.0; rows * out];
        multiply(x, wide, &matrix, out, true, &mut y);
        if let Some(bias) = self.weights.find(&format!("{name}.bias")) {
            y.chunks_mut(out).for_each(|row| add(row, &bias));
        }
        y
    }

    /// Each row to a middle of 0 and a spread of 1, then the learned size and shift.
    pub fn level(&self, name: &str, x: &[f32], least: f32) -> Vec<f32> {
        let size = self.get(&format!("{name}.weight"));
        let shift = self.get(&format!("{name}.bias"));
        let mut y = x.to_vec();
        for row in y.chunks_mut(size.len()) {
            let n = row.len() as f32;
            let middle = row.iter().sum::<f32>() / n;
            let spread = row.iter().map(|v| (v - middle) * (v - middle)).sum::<f32>() / n;
            let one = 1.0 / (spread + least).sqrt();
            for ((v, a), b) in row.iter_mut().zip(&size).zip(&shift) {
                *v = (*v - middle) * one * a + b;
            }
        }
        y
    }

    /// Only the spread, without a shift.
    pub fn scale(&self, name: &str, x: &[f32]) -> Vec<f32> {
        let size = self.get(&format!("{name}.weight"));
        let mut y = x.to_vec();
        for row in y.chunks_mut(size.len()) {
            let spread = row.iter().map(|v| v * v).sum::<f32>() / row.len() as f32;
            let one = 1.0 / (spread + 1e-6).sqrt();
            row.iter_mut().zip(&size).for_each(|(v, a)| *v *= a * one);
        }
        y
    }
}

pub fn add(x: &mut [f32], y: &[f32]) {
    x.iter_mut().zip(y).for_each(|(a, b)| *a += b);
}

/// `x` has rows of `wide`, `y` gets rows of `out`. `turned`: the matrix has a row for each output.
pub fn multiply(x: &[f32], wide: usize, matrix: &[f32], out: usize, turned: bool, y: &mut [f32]) {
    let rows = y.len() / out;
    assert!(x.len() >= rows * wide && matrix.len() >= wide * out);
    let (down, across) = if turned { (1, wide as isize) } else { (out as isize, 1) };
    let part = rows.div_ceil(threads() * 4).max(1);
    in_parts(y.chunks_mut(part * out).enumerate(), |(i, y)| {
        // SAFETY: the sizes are checked above, and each part of `y` is written by one thread.
        unsafe {
            let x = x[i * part * wide..].as_ptr();
            let (n, m) = (y.len() / out, matrix.as_ptr());
            sgemm(
                n, wide, out, 1.0, x, wide as isize, 1, m, down, across, 0.0, y.as_mut_ptr(),
                out as isize, 1,
            );
        }
    });
}

/// Does all of it on several processors, each taking the next part when it is done.
pub fn in_parts<T: Send>(parts: impl Iterator<Item = T> + Send, work: impl Fn(T) + Sync) {
    let parts = Mutex::new(parts);
    std::thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| {
                loop {
                    let Some(part) = parts.lock().unwrap().next() else { break };
                    work(part);
                }
            });
        }
    });
}

/// Changes each number by itself.
pub fn each(x: &mut [f32], change: impl Fn(f32) -> f32 + Sync) {
    let part = x.len().div_ceil(threads()).max(1);
    in_parts(x.chunks_mut(part), |x| x.iter_mut().for_each(|v| *v = change(*v)));
}

const HEAD: usize = 64;

/// What each row of `q` takes from all rows of `v`, by how well it fits to `k`. `bias` has
/// heads x rows of q x rows of k.
pub fn attend(
    q: &[f32],
    k: &[f32],
    v: &[f32],
    heads: usize,
    scale: f32,
    bias: Option<&[f32]>,
) -> Vec<f32> {
    const ROWS: usize = 128;
    let wide = heads * HEAD;
    let (n, m) = (q.len() / wide, k.len() / wide);
    assert!(v.len() >= m * wide && bias.is_none_or(|b| b.len() >= heads * n * m));
    let mut out = vec![0.0; n * wide];
    struct Out(*mut f32);
    // SAFETY: every thread writes only the rows and columns of the parts that it took.
    unsafe impl Sync for Out {}
    let to = Out(out.as_mut_ptr());
    let to = &to;
    let next = AtomicUsize::new(0);
    let step = wide as isize;
    std::thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| {
                let mut fit = vec![0f32; ROWS * m];
                loop {
                    let part = next.fetch_add(1, Ordering::Relaxed);
                    let (head, from) = (part % heads, part / heads * ROWS);
                    if from >= n {
                        break;
                    }
                    let rows = ROWS.min(n - from);
                    let fit = &mut fit[..rows * m];
                    let (q, k, v) = (&q[from * wide + head * HEAD..], &k[head * HEAD..], &v[head * HEAD..]);
                    // SAFETY: q, k, v and out have rows of `wide`, and a head lies within one.
                    unsafe {
                        sgemm(
                            rows, HEAD, m, scale, q.as_ptr(), step, 1, k.as_ptr(), 1, step, 0.0,
                            fit.as_mut_ptr(), m as isize, 1,
                        );
                    }
                    if let Some(bias) = bias {
                        add(fit, &bias[(head * n + from) * m..]);
                    }
                    fit.chunks_mut(m).for_each(shares);
                    // SAFETY: as above.
                    unsafe {
                        let to = to.0.add(from * wide + head * HEAD);
                        sgemm(
                            rows, m, HEAD, 1.0, fit.as_ptr(), m as isize, 1, v.as_ptr(), step, 1,
                            0.0, to, step, 1,
                        );
                    }
                }
            });
        }
    });
    out
}

/// Turns fits into shares of 1.
fn shares(row: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // SAFETY: asked for just now.
        unsafe { shares_wide(row) };
        return;
    }
    shares_plain(row);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
fn shares_wide(row: &mut [f32]) {
    shares_plain(row);
}

#[inline(always)]
fn shares_plain(row: &mut [f32]) {
    let mut top = [f32::MIN; 8];
    let (eights, rest) = row.as_chunks::<8>();
    for eight in eights {
        for (t, v) in top.iter_mut().zip(eight) {
            *t = if *v > *t { *v } else { *t };
        }
    }
    let top = top.iter().chain(rest).fold(f32::MIN, |a, b| a.max(*b));
    let mut sum = [0f32; 8];
    let (eights, rest) = row.as_chunks_mut::<8>();
    for eight in eights {
        for (s, v) in sum.iter_mut().zip(eight) {
            *v = exp(*v - top);
            *s += *v;
        }
    }
    for (s, v) in sum.iter_mut().zip(rest) {
        *v = exp(*v - top);
        *s += *v;
    }
    let one = 1.0 / sum.iter().sum::<f32>();
    row.iter_mut().for_each(|v| *v *= one);
}

/// Good to about 4 digits, and the compiler can do eight at once.
#[inline(always)]
pub fn exp(x: f32) -> f32 {
    let x = if x < -87.0 { -87.0 } else { x };
    let x = if x > 87.0 { 87.0 } else { x } * std::f32::consts::LOG2_E;
    let whole = x.floor();
    let r = x - whole;
    let p = 1.0
        + r * (std::f32::consts::LN_2
            + r * (0.240_226_5 + r * (0.055_504_1 + r * (0.009_618_1 + r * 0.001_333_4))));
    f32::from_bits(((whole as i32 + 127) << 23) as u32) * p
}

pub fn silu(x: f32) -> f32 {
    x / (1.0 + exp(-x))
}

pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}

pub fn gelu(x: f32) -> f32 {
    let z = x.abs() * std::f32::consts::FRAC_1_SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let p = 0.254_829_6 + t * (-0.284_496_72 + t * (1.421_413_8 + t * (-1.453_152 + t * 1.061_405_4)));
    let erf = 1.0 - t * p * exp(-z * z);
    0.5 * x * (1.0 + if x < 0.0 { -erf } else { erf })
}

/// The other common version of it.
pub fn gelu_tanh(x: f32) -> f32 {
    0.5 * x * (1.0 + (0.797_884_6 * (x + 0.044_715 * x * x * x)).tanh())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_the_real_ones() {
        for i in -800..800 {
            let x = i as f32 * 0.1;
            assert!((exp(x) / x.exp() - 1.0).abs() < 1e-4, "{x}");
        }
        assert!((gelu(1.0) - 0.841_345).abs() < 1e-5 && (gelu(-1.0) + 0.158_655).abs() < 1e-5);
        let mut row = [1.0, 2.0, 3.0];
        shares(&mut row);
        assert!((row[2] - 0.665_241).abs() < 1e-5, "{row:?}");
    }
}
