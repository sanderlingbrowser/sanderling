//! Cuts text into the 4000 pieces that the voice knows, as its `tokenizer.json` says: a unigram
//! model in the way of SentencePiece. Only what this one file needs is here.

use std::collections::HashMap;

use serde::Deserialize;

/// Stands for a space.
const SPACE: char = '▁';
/// How much worse than the worst piece a letter is that there is no piece for.
const UNKNOWN: f64 = 10.0;

#[derive(Deserialize)]
struct File {
    model: Model,
}

#[derive(Deserialize)]
struct Model {
    r#type: String,
    unk_id: u32,
    vocab: Vec<(String, f64)>,
    byte_fallback: bool,
}

pub(crate) struct Tokenizer {
    pieces: HashMap<String, (u32, f64)>,
    names: Vec<String>,
    /// The pieces for single bytes.
    bytes: Vec<u32>,
    longest: usize,
    worst: f64,
    unknown: u32,
}

impl Tokenizer {
    pub(crate) fn new(json: &[u8]) -> Result<Self, String> {
        let File { model } = serde_json::from_slice(json).map_err(|error| error.to_string())?;
        if model.r#type != "Unigram" || !model.byte_fallback {
            return Err("this is another kind of tokenizer".into());
        }
        let names: Vec<String> = model.vocab.iter().map(|(name, _)| name.clone()).collect();
        let pieces: HashMap<_, _> = (model.vocab.into_iter().zip(0..))
            .map(|((name, score), id)| (name, (id, score)))
            .collect();
        let bytes = (0..=255_u8)
            .map(|byte| pieces.get(&format!("<0x{byte:02X}>")).map(|(id, _)| *id))
            .collect::<Option<_>>()
            .ok_or("there are bytes without a piece")?;
        Ok(Self {
            longest: names.iter().map(String::len).max().unwrap_or(0),
            worst: pieces.values().map(|(_, score)| *score).fold(0.0, f64::min),
            unknown: model.unk_id,
            pieces,
            names,
            bytes,
        })
    }

    /// Adds the best pieces for a word, which begins with the sign for a space.
    fn cut(&self, word: &str, ids: &mut Vec<u32>) {
        // For each place the score of the best way there, where its last piece began, and which
        // piece that was.
        let mut best: Vec<Option<(f64, usize, u32)>> = vec![None; word.len() + 1];
        best[0] = Some((0.0, 0, self.unknown));
        for (start, letter) in word.char_indices() {
            let Some((score, ..)) = best[start] else {
                continue;
            };
            let mut reach = |end: usize, id: u32, score: f64| {
                if best[end].is_none_or(|(old, ..)| score > old) {
                    best[end] = Some((score, start, id));
                }
            };
            let mut has_letter = false;
            for end in start + 1..=word.len().min(start + self.longest) {
                if let Some((id, piece)) =
                    word.get(start..end).and_then(|text| self.pieces.get(text))
                {
                    reach(end, *id, score + piece);
                    has_letter |= end == start + letter.len_utf8();
                }
            }
            if !has_letter {
                reach(start + letter.len_utf8(), self.unknown, score + self.worst - UNKNOWN);
            }
        }
        let first = ids.len();
        let mut end = word.len();
        while end > 0 {
            let Some((_, start, id)) = best[end] else {
                return;
            };
            if id == self.unknown {
                ids.extend(
                    word[start..end].bytes().rev().map(|byte| self.bytes[usize::from(byte)]),
                );
            } else {
                ids.push(id);
            }
            end = start;
        }
        ids[first..].reverse();
    }
}

impl ptts::Tokenizer for Tokenizer {
    fn encode(&self, text: &str) -> xn::Result<Vec<u32>> {
        let mut ids = Vec::new();
        if text.is_empty() {
            return Ok(ids);
        }
        let text: String = [SPACE]
            .into_iter()
            .chain(text.chars().map(|c| if c == ' ' { SPACE } else { c }))
            .collect();
        // Each word has the space before it.
        let mut start = 0;
        for (end, _) in text.match_indices(SPACE).skip(1) {
            self.cut(&text[start..end], &mut ids);
            start = end;
        }
        self.cut(&text[start..], &mut ids);
        Ok(ids)
    }

    fn decode(&self, ids: &[u32]) -> xn::Result<String> {
        let mut text = Vec::new();
        for &id in ids {
            match self.bytes.iter().position(|&byte| byte == id) {
                Some(byte) => text.push(byte as u8),
                None => text.extend(self.names.get(id as usize).map_or("", String::as_str).bytes()),
            }
        }
        let text = String::from_utf8_lossy(&text).replace(SPACE, " ");
        Ok(text.strip_prefix(' ').unwrap_or(&text).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use ptts::Tokenizer as _;

    use super::*;

    fn small() -> Tokenizer {
        let mut vocab = vec![("<unk>".to_owned(), 0.0)];
        vocab.extend((0..=255).map(|byte| (format!("<0x{byte:02X}>"), 0.0)));
        for (piece, score) in [
            ("▁", -3.0),
            ("▁the", -2.0),
            ("▁t", -2.5),
            ("h", -5.0),
            ("e", -4.0),
            ("he", -3.5),
            ("n", -4.0),
        ] {
            vocab.push((piece.to_owned(), score));
        }
        let model = serde_json::json!({
            "type": "Unigram", "unk_id": 0, "vocab": vocab, "byte_fallback": true,
        });
        Tokenizer::new(serde_json::json!({ "model": model }).to_string().as_bytes()).unwrap()
    }

    #[test]
    fn takes_the_best_way() {
        let tokenizer = small();
        let names = |text| -> Vec<String> {
            let ids = tokenizer.encode(text).unwrap();
            ids.iter().map(|&id| tokenizer.names[id as usize].clone()).collect()
        };
        assert_eq!(names("the then"), ["▁the", "▁the", "n"]);
        assert_eq!(names("he"), ["▁", "he"]);
        assert_eq!(names("é  e"), ["▁", "<0xC3>", "<0xA9>", "▁", "▁", "e"]);
        assert!(names("").is_empty());
        assert_eq!(
            tokenizer.decode(&tokenizer.encode("the é then").unwrap()).unwrap(),
            "the é then"
        );
    }
}
