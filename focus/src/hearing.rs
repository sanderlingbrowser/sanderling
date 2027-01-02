//! Turns speech into words, in English: Moonshine Base by Moonshine AI. Only what that one needs.
//!
//! Three filters make a row of numbers out of every 24 thousandths of a second. The listener works
//! out what is in them, and the writer then finds one piece of a word after the other.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::Deserialize;

use crate::numbers::{Layer, Packed, Published, Source, Table, add, dot, gelu, soften};

/// How many samples a second the sound needs to have, on one channel.
pub const RATE: usize = 16_000;
/// In seconds. The model has not learned from longer sounds.
pub const LONGEST: usize = 30;
/// In samples. Nobody says anything in less.
const SHORTEST: usize = RATE / 5;

const SIZE: usize = 416;
const INNER: usize = 1664;
const LAYERS: usize = 8;
const HEADS: usize = 8;
const PART: usize = SIZE / HEADS;
const PIECES: usize = 32_768;
/// How much of each head's part says where something is.
const TURNED: usize = 32;
/// The length and the step of each filter, and how many numbers it makes.
const FIRST: (usize, usize, usize) = (127, 64, SIZE);
const SECOND: (usize, usize, usize) = (7, 3, 2 * SIZE);
const THIRD: (usize, usize, usize) = (3, 2, SIZE);
/// The rows of the first filter get one more number, so that they can be multiplied as the others.
const FIRST_WIDTH: usize = 128;
const START: usize = 1;
const END: usize = 2;
/// Nobody speaks faster, and a model that is lost repeats itself for ever.
const PIECES_A_SECOND: usize = 7;
const EPSILON: f32 = 1e-5;
/// The first bytes of the small file. Give it another number when that changes.
const MARK: &[u8; 8] = b"SANDEAR1";

struct Attention {
    query: Layer,
    key: Layer,
    value: Layer,
    joined: Layer,
}

struct Listener {
    before_attention: Vec<f32>,
    attention: Attention,
    before_wide: Vec<f32>,
    wide: Layer,
    narrow: Layer,
}

struct Writer {
    before_own: Vec<f32>,
    own: Attention,
    before_heard: Vec<f32>,
    heard: Attention,
    before_wide: Vec<f32>,
    wide: Layer,
    narrow: Layer,
}

pub struct Hearing {
    /// What each piece says. Empty for those that stand for something else.
    pieces: Vec<String>,
    filters: [Layer; 3],
    filtered_scale: Vec<f32>,
    filtered_bias: Vec<f32>,
    listeners: Vec<Listener>,
    after_listening: Vec<f32>,
    words: Table,
    writers: Vec<Writer>,
    after_writing: Vec<f32>,
}

/// Keys and values that a layer looks up, a row for each place.
#[derive(Default)]
struct Known {
    keys: Vec<f32>,
    values: Vec<f32>,
}

/// Writes down what it reads, in the order in which [`Packed`] needs it.
struct Packing<'a> {
    from: Published<'a>,
    file: Vec<u8>,
}

impl Source for Packing<'_> {
    fn table(&mut self, name: &str, rows: usize, width: usize) -> Option<Table> {
        let table = self.from.table(name, rows, width)?;
        self.file.extend(table.cells.iter().map(|cell| cell.cast_unsigned()));
        self.file.extend(table.scales.iter().flat_map(|one| one.to_le_bytes()));
        Some(table)
    }

    fn numbers(&mut self, name: &str, count: usize) -> Option<Vec<f32>> {
        let numbers = self.from.numbers(name, count)?;
        self.file.extend(numbers.iter().flat_map(|one| one.to_le_bytes()));
        Some(numbers)
    }
}

#[derive(Deserialize)]
struct Tokenizer {
    model: TokenizerModel,
}

#[derive(Deserialize)]
struct TokenizerModel {
    vocab: HashMap<String, usize>,
}

impl Hearing {
    /// Makes the file to keep out of the two that its makers publish: the weights (safetensors) and
    /// `tokenizer.json`. It has a quarter of the size.
    pub fn pack(weights: &[u8], tokenizer: &[u8]) -> Option<Vec<u8>> {
        let tokenizer: Tokenizer = serde_json::from_slice(tokenizer).ok()?;
        let mut pieces = vec![String::new(); PIECES];
        for (piece, at) in tokenizer.model.vocab {
            // The list is kept with a line for each.
            if piece.contains('\n') {
                return None;
            }
            *pieces.get_mut(at)? = piece;
        }
        let list = pieces.join("\n");
        let mut file = MARK.to_vec();
        file.extend(u32::try_from(list.len()).ok()?.to_le_bytes());
        file.extend(list.as_bytes());
        let mut packing = Packing { from: Published::new(weights)?, file };
        Self::read(&mut packing, pieces)?;
        Some(packing.file)
    }

    /// From what [`Self::pack`] has made.
    pub fn from_packed(file: &[u8]) -> Option<Self> {
        let mut packed = Packed(file.strip_prefix(MARK)?);
        let length = packed.length()?;
        let list = std::str::from_utf8(packed.take(length)?).ok()?;
        let pieces: Vec<_> = list.split('\n').map(str::to_owned).collect();
        if pieces.len() != PIECES {
            return None;
        }
        let hearing = Self::read(&mut packed, pieces)?;
        packed.0.is_empty().then_some(hearing)
    }

    fn read(source: &mut dyn Source, pieces: Vec<String>) -> Option<Self> {
        let listener = |index: usize, part: &str| format!("model.encoder.layers.{index}.{part}");
        let writer = |index: usize, part: &str| format!("model.decoder.layers.{index}.{part}");
        Some(Self {
            pieces,
            filters: [
                first_filter(source)?,
                filter(source, "model.encoder.conv2", FIRST, SECOND)?,
                filter(source, "model.encoder.conv3", SECOND, THIRD)?,
            ],
            filtered_scale: source.numbers("model.encoder.groupnorm.weight", SIZE)?,
            filtered_bias: source.numbers("model.encoder.groupnorm.bias", SIZE)?,
            listeners: (0..LAYERS)
                .map(|index| {
                    let name = |part| listener(index, part);
                    Some(Listener {
                        before_attention: norm(source, &name("input_layernorm"))?,
                        attention: attention(source, &name("self_attn"))?,
                        before_wide: norm(source, &name("post_attention_layernorm"))?,
                        wide: layer(source, &name("mlp.fc1"), INNER, SIZE)?,
                        narrow: layer(source, &name("mlp.fc2"), SIZE, INNER)?,
                    })
                })
                .collect::<Option<_>>()?,
            after_listening: norm(source, "model.encoder.layer_norm")?,
            words: source.table("model.decoder.embed_tokens.weight", PIECES, SIZE)?,
            writers: (0..LAYERS)
                .map(|index| {
                    let name = |part| writer(index, part);
                    Some(Writer {
                        before_own: norm(source, &name("input_layernorm"))?,
                        own: attention(source, &name("self_attn"))?,
                        before_heard: norm(source, &name("post_attention_layernorm"))?,
                        heard: attention(source, &name("encoder_attn"))?,
                        before_wide: norm(source, &name("final_layernorm"))?,
                        wide: layer(source, &name("mlp.fc1"), 2 * INNER, SIZE)?,
                        narrow: layer(source, &name("mlp.fc2"), SIZE, INNER)?,
                    })
                })
                .collect::<Option<_>>()?,
            after_writing: norm(source, "model.decoder.norm")?,
        })
    }

    /// What is said in a sound, one channel with [`RATE`] samples a second. Only its first
    /// [`LONGEST`] seconds count. None if it is too short, or if the browser should stop waiting:
    /// `goes_on` is asked before each word.
    pub fn words(&self, sound: &[f32], goes_on: impl Fn() -> bool) -> Option<String> {
        let sound = &sound[..sound.len().min(LONGEST * RATE)];
        if sound.len() < SHORTEST {
            return None;
        }
        let heard = self.listen(sound);
        let heard: Vec<Known> = (self.writers.iter())
            .map(|writer| Known {
                keys: writer.heard.key.apply(&heard, heard.len() / SIZE),
                values: writer.heard.value.apply(&heard, heard.len() / SIZE),
            })
            .collect();
        let mut own: Vec<Known> = self.writers.iter().map(|_| Known::default()).collect();
        let most = sound.len() * PIECES_A_SECOND / RATE + 2;
        let mut piece = START;
        let mut bytes = Vec::new();
        for place in 0..most {
            if !goes_on() {
                return None;
            }
            piece = self.write(piece, place, &mut own, &heard);
            if piece == END {
                break;
            }
            bytes.extend_from_slice(&spelled(&self.pieces[piece]));
        }
        Some(String::from_utf8_lossy(&bytes).trim().to_owned())
    }

    fn listen(&self, sound: &[f32]) -> Vec<f32> {
        let mut state = Vec::new();
        for window in sound.windows(FIRST.0).step_by(FIRST.1) {
            state.extend_from_slice(window);
            state.push(0.0);
        }
        let count = state.len() / FIRST_WIDTH;
        let mut state = self.filters[0].apply(&state, count);
        state.iter_mut().for_each(|one| *one = one.tanh());
        // Over all of it, and not for each row.
        normalize(&mut state);
        for row in state.chunks_exact_mut(SIZE) {
            for (one, (scale, bias)) in row.iter_mut().zip(self.filtered_scale.iter().zip(&self.filtered_bias)) {
                *one = *one * scale + bias;
            }
        }
        for (layer, (length, step, _), width) in
            [(&self.filters[1], SECOND, FIRST.2), (&self.filters[2], THIRD, SECOND.2)]
        {
            // The filter's weights lie by number first and then by time.
            let rows = state.len() / width;
            let count = (rows + step).saturating_sub(length) / step;
            let mut windows = vec![0.0; count * length * width];
            for (at, window) in windows.chunks_exact_mut(length * width).enumerate() {
                for time in 0..length {
                    let row = &state[(at * step + time) * width..][..width];
                    for (number, one) in row.iter().enumerate() {
                        window[number * length + time] = *one;
                    }
                }
            }
            state = layer.apply(&windows, count);
            state.iter_mut().for_each(|one| *one = gelu(*one));
        }
        let count = state.len() / SIZE;
        for listener in &self.listeners {
            let input = scaled(&state, &listener.before_attention);
            let mut known = Known::default();
            let mixed = listener.attention.own(&input, 0, &mut known);
            add(&mut state, &mixed);
            let input = scaled(&state, &listener.before_wide);
            let mut wide = listener.wide.apply(&input, count);
            wide.iter_mut().for_each(|one| *one = gelu(*one));
            add(&mut state, &listener.narrow.apply(&wide, count));
        }
        scaled(&state, &self.after_listening)
    }

    /// The piece after this one.
    fn write(&self, piece: usize, place: usize, own: &mut [Known], heard: &[Known]) -> usize {
        let mut state = vec![0.0; SIZE];
        self.words.add_row(piece, &mut state);
        for (writer, (own, heard)) in self.writers.iter().zip(own.iter_mut().zip(heard)) {
            let input = scaled(&state, &writer.before_own);
            add(&mut state, &writer.own.own(&input, place, own));
            let input = scaled(&state, &writer.before_heard);
            let query = writer.heard.query.apply(&input, 1);
            add(&mut state, &writer.heard.look_up(&query, heard));
            let input = scaled(&state, &writer.before_wide);
            let mut wide = writer.wide.apply(&input, 1);
            let gate = wide.split_off(INNER);
            for (one, gate) in wide.iter_mut().zip(gate) {
                *one *= gate / (1.0 + (-gate).exp());
            }
            add(&mut state, &writer.narrow.apply(&wide, 1));
        }
        let state = scaled(&state, &self.after_writing);
        let likely = self.words.times(&state);
        let best = likely.iter().enumerate().max_by(|(_, one), (_, other)| one.total_cmp(other));
        best.map_or(END, |(piece, _)| piece)
    }
}

impl Attention {
    /// Over its own rows, the first of which is at `place`, and those that are known from before.
    fn own(&self, input: &[f32], place: usize, known: &mut Known) -> Vec<f32> {
        let count = input.len() / SIZE;
        let mut query = self.query.apply(input, count);
        let mut keys = self.key.apply(input, count);
        turn(&mut query, place);
        turn(&mut keys, place);
        known.keys.extend(keys);
        known.values.extend(self.value.apply(input, count));
        self.look_up(&query, known)
    }

    fn look_up(&self, query: &[f32], known: &Known) -> Vec<f32> {
        let count = query.len() / SIZE;
        let mut mixed = vec![0.0; query.len()];
        let mut weights = vec![0.0; known.keys.len() / SIZE];
        // The makers' program fills up each part to 56 numbers before it works this out.
        let scale = 1.0 / 56.0f32.sqrt();
        for head in 0..HEADS {
            for row in 0..count {
                let at = row * SIZE + head * PART;
                let wanted = &query[at..at + PART];
                for (weight, keys) in weights.iter_mut().zip(known.keys.chunks_exact(SIZE)) {
                    *weight = dot(wanted, &keys[head * PART..][..PART]) * scale;
                }
                soften(&mut weights);
                let to = &mut mixed[at..at + PART];
                for (weight, values) in weights.iter().zip(known.values.chunks_exact(SIZE)) {
                    for (to, from) in to.iter_mut().zip(&values[head * PART..][..PART]) {
                        *to += weight * from;
                    }
                }
            }
        }
        self.joined.apply(&mixed, count)
    }
}

fn attention(source: &mut dyn Source, name: &str) -> Option<Attention> {
    let mut part = |part: &str| {
        let table = source.table(&format!("{name}.{part}.weight"), SIZE, SIZE)?;
        Some(Layer { table, bias: vec![0.0; SIZE] })
    };
    Some(Attention {
        query: part("q_proj")?,
        key: part("k_proj")?,
        value: part("v_proj")?,
        joined: part("o_proj")?,
    })
}

fn layer(source: &mut dyn Source, name: &str, rows: usize, width: usize) -> Option<Layer> {
    crate::numbers::layer(source, name, rows, width)
}

fn norm(source: &mut dyn Source, name: &str) -> Option<Vec<f32>> {
    source.numbers(&format!("{name}.weight"), SIZE)
}

fn filter(
    source: &mut dyn Source,
    name: &str,
    before: (usize, usize, usize),
    (length, _, rows): (usize, usize, usize),
) -> Option<Layer> {
    layer(source, name, rows, before.2 * length)
}

fn first_filter(source: &mut dyn Source) -> Option<Layer> {
    let numbers = source.numbers("model.encoder.conv1.weight", FIRST.2 * FIRST.0)?;
    let mut wider = Vec::with_capacity(FIRST.2 * FIRST_WIDTH);
    for row in numbers.chunks_exact(FIRST.0) {
        wider.extend_from_slice(row);
        wider.push(0.0);
    }
    Some(Layer { table: Table::new(&wider, FIRST_WIDTH), bias: vec![0.0; FIRST.2] })
}

/// Gives all of them together a mean of 0 and a spread of 1.
fn normalize(numbers: &mut [f32]) {
    let count = numbers.len().max(1) as f32;
    let mean = numbers.iter().sum::<f32>() / count;
    let spread = numbers.iter().map(|one| (one - mean).powi(2)).sum::<f32>() / count;
    let scale = 1.0 / (spread + EPSILON).sqrt();
    numbers.iter_mut().for_each(|one| *one = (*one - mean) * scale);
}

/// The same for each row, and then times the scale that was learned.
fn scaled(state: &[f32], scale: &[f32]) -> Vec<f32> {
    let mut state = state.to_vec();
    for row in state.chunks_exact_mut(SIZE) {
        normalize(row);
        row.iter_mut().zip(scale).for_each(|(one, scale)| *one *= scale);
    }
    state
}

/// Writes into rows where they are, by turning pairs of numbers: the later, the further.
fn turn(rows: &mut [f32], place: usize) {
    for (at, row) in rows.chunks_exact_mut(SIZE).enumerate() {
        let turns: [(f32, f32); TURNED / 2] = std::array::from_fn(|pair| {
            let speed = 10_000f32.powf(-((2 * pair) as f32) / TURNED as f32);
            ((place + at) as f32 * speed).sin_cos()
        });
        for part in row.chunks_exact_mut(PART) {
            for (pair, (sin, cos)) in part.as_chunks_mut::<2>().0.iter_mut().zip(turns) {
                *pair = [pair[0] * cos - pair[1] * sin, pair[1] * cos + pair[0] * sin];
            }
        }
    }
}

/// The bytes that a piece stands for.
fn spelled(piece: &str) -> Cow<'_, [u8]> {
    let byte = piece.strip_prefix("<0x").and_then(|rest| rest.strip_suffix('>'));
    if let Some(byte) = byte.and_then(|digits| u8::from_str_radix(digits, 16).ok()) {
        return Cow::Owned(vec![byte]);
    }
    if piece.starts_with('<') && piece.ends_with('>') && piece.len() > 1 {
        return Cow::Borrowed(b"");
    }
    Cow::Owned(piece.replace('▁', " ").into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spells_pieces() {
        let all: Vec<u8> = ["▁Caf", "<0xC3>", "<0xA9>", "</s>", "▁a", "<"].iter().flat_map(|one| spelled(one).into_owned()).collect();
        assert_eq!(String::from_utf8(all).unwrap(), " Café a<");
    }

    #[test]
    fn turning_keeps_lengths() {
        let mut rows = vec![1.0; 2 * SIZE];
        turn(&mut rows, 0);
        assert!(rows[..SIZE].iter().all(|one| *one == 1.0));
        assert!((rows[SIZE] - (1f32.cos() - 1f32.sin())).abs() < 1e-6);
        assert!((dot(&rows[SIZE..], &rows[SIZE..]) - SIZE as f32).abs() < 1e-2);
    }

    #[test]
    fn damaged_files_are_refused() {
        for file in [&b""[..], MARK, b"SANDEAR1\xff\xff\xff\xff", b"SANDEAR1\0\0\0\0"] {
            assert!(Hearing::from_packed(file).is_none());
            assert!(Hearing::pack(file, b"{}").is_none());
        }
    }
}
