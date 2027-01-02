//! Tables of weights and what models do with them, and the files that they come from.

use std::collections::HashMap;

use serde::Deserialize;

/// A table of weights. A row times its scale is what it was before.
pub(crate) struct Table {
    pub(crate) width: usize,
    pub(crate) cells: Vec<i8>,
    pub(crate) scales: Vec<f32>,
}

/// A table with a number that is added to each of its results.
pub(crate) struct Layer {
    pub(crate) table: Table,
    pub(crate) bias: Vec<f32>,
}

/// Where the weights come from.
pub(crate) trait Source {
    fn table(&mut self, name: &str, rows: usize, width: usize) -> Option<Table>;
    fn numbers(&mut self, name: &str, count: usize) -> Option<Vec<f32>>;
}

pub(crate) fn layer(source: &mut dyn Source, name: &str, rows: usize, width: usize) -> Option<Layer> {
    Some(Layer {
        table: source.table(&format!("{name}.weight"), rows, width)?,
        bias: source.numbers(&format!("{name}.bias"), rows)?,
    })
}

impl Table {
    pub(crate) fn new(numbers: &[f32], width: usize) -> Self {
        let mut cells = Vec::with_capacity(numbers.len());
        let mut scales = Vec::with_capacity(numbers.len() / width);
        for row in numbers.chunks_exact(width) {
            let largest = row.iter().fold(0.0f32, |largest, one| largest.max(one.abs()));
            let scale = if largest > 0.0 { largest / 127.0 } else { 1.0 };
            cells.extend(row.iter().map(|one| (one / scale).round() as i8));
            scales.push(scale);
        }
        Self { width, cells, scales }
    }

    fn rows(&self) -> usize {
        self.scales.len()
    }

    pub(crate) fn add_row(&self, row: usize, to: &mut [f32]) {
        let scale = self.scales[row];
        let cells = &self.cells[row * self.width..][..self.width];
        for (to, cell) in to.iter_mut().zip(cells) {
            *to += f32::from(*cell) * scale;
        }
    }
}

impl Table {
    /// One row of input with each row.
    pub(crate) fn times(&self, input: &[f32]) -> Vec<f32> {
        let mut output = vec![0.0; self.scales.len()];
        multiply(self, &vec![0.0; self.scales.len()], input, &mut output);
        output
    }
}

impl Layer {
    /// `input` has `count` rows, and so has the result.
    pub(crate) fn apply(&self, input: &[f32], count: usize) -> Vec<f32> {
        let rows = self.bias.len();
        let mut output = vec![0.0; count * rows];
        multiply_at_once(&self.table, &self.bias, input, &mut output);
        output
    }
}

pub(crate) fn add(to: &mut [f32], from: &[f32]) {
    to.iter_mut().zip(from).for_each(|(to, from)| *to += from);
}

/// Makes them positive, with a sum of 1.
pub(crate) fn soften(weights: &mut [f32]) {
    let largest = weights.iter().copied().fold(f32::MIN, f32::max);
    weights.iter_mut().for_each(|one| *one = (*one - largest).exp());
    let sum: f32 = weights.iter().sum();
    weights.iter_mut().for_each(|one| *one /= sum);
}

pub(crate) fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf(x * std::f32::consts::FRAC_1_SQRT_2))
}

/// Right to 7 places, from Abramowitz and Stegun, 7.1.26.
pub(crate) fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let sum = t * (0.254_829_6 + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    (1.0 - sum * (-x * x).exp()).copysign(x)
}

pub(crate) fn dot(one: &[f32], other: &[f32]) -> f32 {
    /// Sums side by side, which every processor does at once.
    const LANES: usize = 4;
    let ((one, one_rest), (other, other_rest)) = (one.as_chunks::<LANES>(), other.as_chunks::<LANES>());
    let mut sums = [0.0f32; LANES];
    for (one, other) in one.iter().zip(other) {
        for lane in 0..LANES {
            sums[lane] += one[lane] * other[lane];
        }
    }
    let rest: f32 = one_rest.iter().zip(other_rest).map(|(one, other)| one * other).sum();
    sums.iter().sum::<f32>() + rest
}

/// The same as [`multiply`], on several threads if that is worth it.
fn multiply_at_once(table: &Table, bias: &[f32], input: &[f32], output: &mut [f32]) {
    /// Starting a thread takes about as long as this many products.
    const WORTH_IT: usize = 4_000_000;
    let count = input.len() / table.width;
    let wanted = input.len() * table.rows() / WORTH_IT;
    let threads = wanted.min(threads()).min(count);
    if threads < 2 {
        return multiply(table, bias, input, output);
    }
    let rows = count.div_ceil(threads);
    std::thread::scope(|scope| {
        let parts = input.chunks(rows * table.width).zip(output.chunks_mut(rows * table.rows()));
        for (input, output) in parts {
            scope.spawn(move || multiply(table, bias, input, output));
        }
    });
}

/// Half of what the computer has, as somebody is using the rest.
fn threads() -> usize {
    static COUNT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *COUNT.get_or_init(|| std::thread::available_parallelism().map_or(1, |all| all.get() / 2).clamp(1, 4))
}

/// Each row of the input with each row of the table.
pub(crate) fn multiply(table: &Table, bias: &[f32], input: &[f32], output: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // SAFETY: The processor has both.
        return unsafe { multiply_fast(table, bias, input, output) };
    }
    multiply_with(table, bias, input, output, |sum, one, other| sum + one * other);
}

/// The same code, for which the compiler may use what newer processors have.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
pub(crate) fn multiply_fast(table: &Table, bias: &[f32], input: &[f32], output: &mut [f32]) {
    multiply_with(table, bias, input, output, |sum, one, other| one.mul_add(other, sum));
}

#[inline(always)]
pub(crate) fn multiply_with(
    table: &Table,
    bias: &[f32],
    input: &[f32],
    output: &mut [f32],
    add: impl Fn(f32, f32, f32) -> f32 + Copy,
) {
    /// How many sums are made side by side.
    const LANES: usize = 32;
    /// The widest table there is, in hearing.rs.
    const WIDEST: usize = 2912;
    let width = table.width;
    // The widths of these models are multiples of it.
    debug_assert_eq!(width % LANES, 0);
    let mut wide = [0.0f32; WIDEST];
    let rows = table.cells.chunks_exact(width).zip(table.scales.iter().zip(bias));
    for (row, (cells, (scale, bias))) in rows.enumerate() {
        for (wide, cell) in wide.iter_mut().zip(cells) {
            *wide = f32::from(*cell);
        }
        let inputs = input.chunks_exact(width);
        for (input, output) in inputs.zip(output.chunks_exact_mut(table.rows())) {
            let mut sums = [0.0f32; LANES];
            for (cells, input) in wide[..width].as_chunks::<LANES>().0.iter().zip(input.as_chunks::<LANES>().0) {
                for lane in 0..LANES {
                    sums[lane] = add(sums[lane], cells[lane], input[lane]);
                }
            }
            output[row] = sums.iter().sum::<f32>() * scale + bias;
        }
    }
}

/// The file of the makers: how long the description is, the description as JSON, then the numbers.
pub(crate) struct Published<'a> {
    about: HashMap<String, Value>,
    numbers: &'a [u8],
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Value {
    Tensor { dtype: String, shape: Vec<usize>, data_offsets: [usize; 2] },
    Other(serde::de::IgnoredAny),
}

impl<'a> Published<'a> {
    pub(crate) fn new(file: &'a [u8]) -> Option<Self> {
        let (length, rest) = file.split_first_chunk::<8>()?;
        let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
        let (about, numbers) = rest.split_at_checked(length)?;
        Some(Self { about: serde_json::from_slice(about).ok()?, numbers })
    }
}

impl Source for Published<'_> {
    fn table(&mut self, name: &str, rows: usize, width: usize) -> Option<Table> {
        Some(Table::new(&self.numbers(name, rows * width)?, width))
    }

    fn numbers(&mut self, name: &str, count: usize) -> Option<Vec<f32>> {
        let Value::Tensor { dtype, shape, data_offsets: [start, end] } = self.about.get(name)? else {
            return None;
        };
        if dtype != "F32" || shape.iter().product::<usize>() != count {
            return None;
        }
        let bytes = self.numbers.get(*start..*end).filter(|bytes| bytes.len() == 4 * count)?;
        Some(floats(bytes))
    }
}

/// What is left of the small file.
pub(crate) struct Packed<'a>(pub(crate) &'a [u8]);

impl<'a> Packed<'a> {
    pub(crate) fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    pub(crate) fn length(&mut self) -> Option<usize> {
        let (length, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        usize::try_from(u32::from_le_bytes(*length)).ok()
    }
}

impl Source for Packed<'_> {
    fn table(&mut self, _: &str, rows: usize, width: usize) -> Option<Table> {
        let cells = self.take(rows * width)?.iter().map(|cell| cell.cast_signed()).collect();
        Some(Table { width, cells, scales: self.numbers("", rows)? })
    }

    fn numbers(&mut self, _: &str, count: usize) -> Option<Vec<f32>> {
        Some(floats(self.take(4 * count)?))
    }
}

pub(crate) fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|four| f32::from_le_bytes(*four)).collect()
}

