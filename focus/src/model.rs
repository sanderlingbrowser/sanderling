//! The model that turns a short text into numbers, so that texts about the same have similar ones:
//! bge-small-en-v1.5, of the kind BERT. Only what that one needs.
//!
//! Its weights come as 32-bit numbers and are kept as 8-bit ones, each row with a scale of its own.
//! That takes a quarter of the memory.

use serde::Deserialize;
use std::collections::HashMap;

use crate::words::Words;

/// How many numbers a text becomes.
pub const SIZE: usize = 384;
const LAYERS: usize = 12;
const HEADS: usize = 12;
const INNER: usize = 1536;
const MOST_PIECES: usize = 512;
/// The start of a title and what a page says about itself fit in there.
const LONGEST: usize = 64;
const EPSILON: f32 = 1e-12;
/// The first bytes of the file with the small weights. Give it another number when that changes.
const MARK: &[u8; 8] = b"SANDFOC1";

pub type Meaning = Vec<f32>;

/// A table of weights. A row times its scale is what it was before.
struct Table {
    width: usize,
    cells: Vec<i8>,
    scales: Vec<f32>,
}

/// A table with a number that is added to each of its results.
struct Layer {
    table: Table,
    bias: Vec<f32>,
}

struct Norm {
    scale: Vec<f32>,
    bias: Vec<f32>,
}

struct Block {
    query: Layer,
    key: Layer,
    value: Layer,
    joined: Layer,
    after_attention: Norm,
    wide: Layer,
    narrow: Layer,
    after_all: Norm,
}

pub struct Model {
    words: Words,
    pieces: Table,
    places: Table,
    /// All text is of the first kind, so there is one row.
    kind: Vec<f32>,
    norm: Norm,
    blocks: Vec<Block>,
}

/// Where the weights come from.
trait Source {
    fn table(&mut self, name: &str, rows: usize, width: usize) -> Option<Table>;
    fn numbers(&mut self, name: &str, count: usize) -> Option<Vec<f32>>;
}

impl Model {
    /// From the file as its makers publish it (safetensors) and the list of its pieces.
    pub fn from_published(file: &[u8], list: &str) -> Option<Self> {
        Self::read(&mut Published::new(file)?, list)
    }

    /// From what [`Self::pack`] has made.
    pub fn from_packed(file: &[u8]) -> Option<Self> {
        let mut packed = Packed(file.strip_prefix(MARK)?);
        let length = packed.length()?;
        let list = std::str::from_utf8(packed.take(length)?).ok()?;
        let model = Self::read(&mut packed, list)?;
        packed.0.is_empty().then_some(model)
    }

    fn read(source: &mut dyn Source, list: &str) -> Option<Self> {
        let words = Words::new(list)?;
        let count = words.len();
        let mut model = Self {
            words,
            pieces: source.table("embeddings.word_embeddings.weight", count, SIZE)?,
            places: source.table("embeddings.position_embeddings.weight", MOST_PIECES, SIZE)?,
            kind: source.numbers("embeddings.token_type_embeddings.weight", 2 * SIZE)?,
            norm: norm(source, "embeddings.LayerNorm")?,
            blocks: Vec::new(),
        };
        for index in 0..LAYERS {
            let name = |part: &str| format!("encoder.layer.{index}.{part}");
            model.blocks.push(Block {
                query: layer(source, &name("attention.self.query"), SIZE, SIZE)?,
                key: layer(source, &name("attention.self.key"), SIZE, SIZE)?,
                value: layer(source, &name("attention.self.value"), SIZE, SIZE)?,
                joined: layer(source, &name("attention.output.dense"), SIZE, SIZE)?,
                after_attention: norm(source, &name("attention.output.LayerNorm"))?,
                wide: layer(source, &name("intermediate.dense"), INNER, SIZE)?,
                narrow: layer(source, &name("output.dense"), SIZE, INNER)?,
                after_all: norm(source, &name("output.LayerNorm"))?,
            });
        }
        Some(model)
    }

    /// The file to keep. `list` is that of the pieces.
    pub fn pack(&self, list: &str) -> Vec<u8> {
        let mut file = MARK.to_vec();
        file.extend((list.len() as u32).to_le_bytes());
        file.extend(list.as_bytes());
        let mut put = |cells: &[i8], numbers: &[&[f32]]| {
            file.extend(cells.iter().map(|cell| cell.cast_unsigned()));
            file.extend(numbers.iter().flat_map(|all| all.iter()).flat_map(|one| one.to_le_bytes()));
        };
        put(&self.pieces.cells, &[&self.pieces.scales]);
        put(&self.places.cells, &[&self.places.scales]);
        put(&[], &[&self.kind, &self.norm.scale, &self.norm.bias]);
        for block in &self.blocks {
            for layer in [&block.query, &block.key, &block.value, &block.joined] {
                put(&layer.table.cells, &[&layer.table.scales, &layer.bias]);
            }
            put(&[], &[&block.after_attention.scale, &block.after_attention.bias]);
            for layer in [&block.wide, &block.narrow] {
                put(&layer.table.cells, &[&layer.table.scales, &layer.bias]);
            }
            put(&[], &[&block.after_all.scale, &block.after_all.bias]);
        }
        file
    }

    /// What a text means, as numbers whose squares add up to 1.
    pub fn meaning(&self, text: &str) -> Meaning {
        let pieces = self.words.cut(text, LONGEST);
        let count = pieces.len();
        let mut state = vec![0.0; count * SIZE];
        for (place, (row, piece)) in state.chunks_exact_mut(SIZE).zip(&pieces).enumerate() {
            row.copy_from_slice(&self.kind[..SIZE]);
            self.pieces.add_row(*piece as usize, row);
            self.places.add_row(place, row);
        }
        self.norm.apply(&mut state);
        for block in &self.blocks {
            block.apply(&mut state, count);
        }
        // This model has the meaning of all in the first one.
        state.truncate(SIZE);
        let length = dot(&state, &state).sqrt().max(EPSILON);
        state.iter_mut().for_each(|number| *number /= length);
        state
    }
}

/// How similar two texts are, 1 at most.
pub fn likeness(one: &[f32], other: &[f32]) -> f32 {
    dot(one, other)
}

fn layer(source: &mut dyn Source, name: &str, rows: usize, width: usize) -> Option<Layer> {
    Some(Layer {
        table: source.table(&format!("{name}.weight"), rows, width)?,
        bias: source.numbers(&format!("{name}.bias"), rows)?,
    })
}

fn norm(source: &mut dyn Source, name: &str) -> Option<Norm> {
    Some(Norm {
        scale: source.numbers(&format!("{name}.weight"), SIZE)?,
        bias: source.numbers(&format!("{name}.bias"), SIZE)?,
    })
}

impl Table {
    fn new(numbers: &[f32], width: usize) -> Self {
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

    fn add_row(&self, row: usize, to: &mut [f32]) {
        let scale = self.scales[row];
        let cells = &self.cells[row * self.width..][..self.width];
        for (to, cell) in to.iter_mut().zip(cells) {
            *to += f32::from(*cell) * scale;
        }
    }
}

impl Layer {
    /// `input` has `count` rows, and so has the result.
    fn apply(&self, input: &[f32], count: usize) -> Vec<f32> {
        let rows = self.bias.len();
        let mut output = vec![0.0; count * rows];
        multiply(&self.table, &self.bias, input, &mut output);
        output
    }
}

impl Norm {
    fn apply(&self, state: &mut [f32]) {
        for row in state.chunks_exact_mut(SIZE) {
            let mean = row.iter().sum::<f32>() / SIZE as f32;
            let spread = row.iter().map(|one| (one - mean).powi(2)).sum::<f32>() / SIZE as f32;
            let scale = 1.0 / (spread + EPSILON).sqrt();
            for (one, (factor, bias)) in row.iter_mut().zip(self.scale.iter().zip(&self.bias)) {
                *one = (*one - mean) * scale * factor + bias;
            }
        }
    }
}

impl Block {
    fn apply(&self, state: &mut Vec<f32>, count: usize) {
        let attended = self.attend(state, count);
        add(state, &attended);
        self.after_attention.apply(state);
        let mut wide = self.wide.apply(state, count);
        wide.iter_mut().for_each(|one| *one = gelu(*one));
        let narrow = self.narrow.apply(&wide, count);
        add(state, &narrow);
        self.after_all.apply(state);
    }

    fn attend(&self, state: &[f32], count: usize) -> Vec<f32> {
        const PART: usize = SIZE / HEADS;
        let [query, key, value] =
            [&self.query, &self.key, &self.value].map(|layer| layer.apply(state, count));
        let mut mixed = vec![0.0; count * SIZE];
        let mut weights = vec![0.0; count];
        for head in 0..HEADS {
            let part = |all: &[f32], row: usize| {
                let start = row * SIZE + head * PART;
                <[f32; PART]>::try_from(&all[start..start + PART]).expect("has that length")
            };
            for row in 0..count {
                let wanted = part(&query, row);
                for (other, weight) in weights.iter_mut().enumerate() {
                    *weight = dot(&wanted, &part(&key, other)) / (PART as f32).sqrt();
                }
                soften(&mut weights);
                let to = &mut mixed[row * SIZE + head * PART..][..PART];
                for (other, weight) in weights.iter().enumerate() {
                    for (to, from) in to.iter_mut().zip(part(&value, other)) {
                        *to += weight * from;
                    }
                }
            }
        }
        self.joined.apply(&mixed, count)
    }
}

fn add(to: &mut [f32], from: &[f32]) {
    to.iter_mut().zip(from).for_each(|(to, from)| *to += from);
}

/// Makes them positive, with a sum of 1.
fn soften(weights: &mut [f32]) {
    let largest = weights.iter().copied().fold(f32::MIN, f32::max);
    weights.iter_mut().for_each(|one| *one = (*one - largest).exp());
    let sum: f32 = weights.iter().sum();
    weights.iter_mut().for_each(|one| *one /= sum);
}

fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf(x * std::f32::consts::FRAC_1_SQRT_2))
}

/// Right to 7 places, from Abramowitz and Stegun, 7.1.26.
fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let sum = t * (0.254_829_6 + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    (1.0 - sum * (-x * x).exp()).copysign(x)
}

fn dot(one: &[f32], other: &[f32]) -> f32 {
    one.iter().zip(other).map(|(one, other)| one * other).sum()
}

/// Each row of the input with each row of the table.
fn multiply(table: &Table, bias: &[f32], input: &[f32], output: &mut [f32]) {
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
fn multiply_fast(table: &Table, bias: &[f32], input: &[f32], output: &mut [f32]) {
    multiply_with(table, bias, input, output, |sum, one, other| one.mul_add(other, sum));
}

#[inline(always)]
fn multiply_with(
    table: &Table,
    bias: &[f32],
    input: &[f32],
    output: &mut [f32],
    add: impl Fn(f32, f32, f32) -> f32 + Copy,
) {
    /// How many sums are made side by side.
    const LANES: usize = 32;
    let width = table.width;
    // The widths of this model are multiples of it.
    debug_assert_eq!(width % LANES, 0);
    let rows = table.cells.chunks_exact(width).zip(table.scales.iter().zip(bias));
    for (row, (cells, (scale, bias))) in rows.enumerate() {
        let mut wide = [0.0f32; INNER];
        for (wide, cell) in wide.iter_mut().zip(cells) {
            *wide = f32::from(*cell);
        }
        let inputs = input.chunks_exact(width);
        for (input, output) in inputs.zip(output.chunks_exact_mut(bias_len(table))) {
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

fn bias_len(table: &Table) -> usize {
    table.scales.len()
}

/// The file of the makers: how long the description is, the description as JSON, then the numbers.
struct Published<'a> {
    about: HashMap<String, Value>,
    numbers: &'a [u8],
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Value {
    Tensor { dtype: String, shape: Vec<usize>, data_offsets: [usize; 2] },
    Other(serde::de::IgnoredAny),
}

impl<'a> Published<'a> {
    fn new(file: &'a [u8]) -> Option<Self> {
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
struct Packed<'a>(&'a [u8]);

impl<'a> Packed<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn length(&mut self) -> Option<usize> {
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

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|four| f32::from_le_bytes(*four)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiplies() {
        let numbers: Vec<f32> = (0..64).map(|one| one as f32 / 63.0).collect();
        let table = Table::new(&numbers, 32);
        let input = vec![1.0; 64];
        let mut output = vec![0.0; 4];
        multiply(&table, &[0.0, 1.0], &input, &mut output);
        let sums = [numbers[..32].iter().sum::<f32>(), numbers[32..].iter().sum::<f32>() + 1.0];
        for (one, other) in output.iter().zip(sums.iter().chain(&sums)) {
            assert!((one - other).abs() < 0.1, "{one} {other}");
        }
        let mut slow = vec![0.0; 4];
        multiply_with(&table, &[0.0, 1.0], &input, &mut slow, |sum, one, other| sum + one * other);
        assert!(slow.iter().zip(&output).all(|(one, other)| (one - other).abs() < 1e-4));
    }

    #[test]
    fn known_numbers() {
        assert!((erf(0.5) - 0.520_499_9).abs() < 1e-6 && (erf(-0.5) + 0.520_499_9).abs() < 1e-6);
        assert!((gelu(1.0) - 0.841_344_7).abs() < 1e-5);
        let mut weights = [1.0, 1.0];
        soften(&mut weights);
        assert_eq!(weights, [0.5, 0.5]);
    }

    #[test]
    fn damaged_files_are_refused() {
        for file in [&b""[..], b"SANDFOC1", b"SANDFOC1\xff\xff\xff\xff", b"\xff\xff\xff\xff\xff\xff\xff\xff{}"] {
            assert!(Model::from_packed(file).is_none());
            assert!(Model::from_published(file, "[UNK]\n[CLS]\n[SEP]").is_none());
        }
    }
}
