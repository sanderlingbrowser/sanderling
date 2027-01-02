//! The model that turns a short text into numbers, so that texts about the same have similar ones:
//! bge-small-en-v1.5, of the kind BERT. Only what that one needs.
//!
//! Its weights come as 32-bit numbers and are kept as 8-bit ones, each row with a scale of its own.
//! That takes a quarter of the memory.

use crate::numbers::{Layer, Packed, Published, Source, Table, add, dot, gelu, layer, soften};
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

fn norm(source: &mut dyn Source, name: &str) -> Option<Norm> {
    Some(Norm {
        scale: source.numbers(&format!("{name}.weight"), SIZE)?,
        bias: source.numbers(&format!("{name}.bias"), SIZE)?,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::numbers::{erf, multiply, multiply_with};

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
