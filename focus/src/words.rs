//! Cuts text into the pieces that the model knows, as BERT does it (WordPiece, without upper case).

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Longer words are not in any dictionary.
const LONGEST_WORD: usize = 100;

pub struct Words {
    pieces: HashMap<Box<str>, u32>,
    unknown: u32,
    start: u32,
    end: u32,
}

impl Words {
    /// `list` has a piece on each line. None if it is not one of BERT's.
    pub fn new(list: &str) -> Option<Self> {
        let pieces: HashMap<Box<str>, u32> =
            list.lines().zip(0..).map(|(piece, number)| (piece.trim_end().into(), number)).collect();
        let find = |piece: &str| pieces.get(piece).copied();
        let (unknown, start, end) = (find("[UNK]")?, find("[CLS]")?, find("[SEP]")?);
        Some(Self { pieces, unknown, start, end })
    }

    pub fn len(&self) -> usize {
        self.pieces.len()
    }

    /// The numbers of the pieces, `most` at most, with those for the start and the end.
    pub fn cut(&self, text: &str, most: usize) -> Vec<u32> {
        let mut numbers = vec![self.start];
        for word in split(text) {
            if numbers.len() + 1 >= most {
                break;
            }
            self.cut_word(&word, &mut numbers);
        }
        numbers.truncate(most.saturating_sub(1).max(1));
        numbers.push(self.end);
        numbers
    }

    fn cut_word(&self, word: &str, numbers: &mut Vec<u32>) {
        let before = numbers.len();
        if word.chars().count() > LONGEST_WORD {
            return numbers.push(self.unknown);
        }
        let mut rest = word;
        let mut piece = String::new();
        while !rest.is_empty() {
            // The longest one that it starts with.
            let ends = rest.char_indices().map(|(at, letter)| at + letter.len_utf8());
            let ends: Vec<usize> = ends.collect();
            let found = ends.into_iter().rev().find_map(|end| {
                piece.clear();
                if numbers.len() > before {
                    piece.push_str("##");
                }
                piece.push_str(&rest[..end]);
                Some((*self.pieces.get(piece.as_str())?, end))
            });
            let Some((number, end)) = found else {
                numbers.truncate(before);
                return numbers.push(self.unknown);
            };
            numbers.push(number);
            rest = &rest[end..];
        }
    }
}

/// Words and signs, in lower case and without accents.
fn split(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let plain = text.chars().flat_map(char::to_lowercase).nfd();
    for letter in plain.filter(|letter| !is_combining_mark(*letter)) {
        if letter.is_whitespace() {
            words.push(String::new());
        } else if letter.is_control() || letter == '\u{fffd}' {
            // Nothing that anybody reads.
        } else if is_sign(letter) || is_han(letter) {
            words.extend([letter.to_string(), String::new()]);
        } else if let Some(word) = words.last_mut() {
            word.push(letter);
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn is_sign(letter: char) -> bool {
    letter.is_ascii_punctuation()
        || matches!(letter, '\u{a1}' | '\u{a7}' | '\u{ab}' | '\u{b6}' | '\u{b7}' | '\u{bb}' | '\u{bf}')
        || matches!(letter, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}' | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}')
}

fn is_han(letter: char) -> bool {
    matches!(letter, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_like_bert() {
        let words = Words::new("[PAD]\n[UNK]\n[CLS]\n[SEP]\nrock\n##et\n##s\n!\ncafe\n").unwrap();
        assert_eq!(words.cut("Rockets!  CAFÉ", 64), [2, 4, 5, 6, 7, 8, 3]);
        assert_eq!(words.cut("moon rock", 64), [2, 1, 4, 3]);
        assert_eq!(words.cut("rockets rockets", 4), [2, 4, 5, 3]);
        assert_eq!(words.cut("", 64), [2, 3]);
        assert_eq!(words.cut(&"a".repeat(5000), 64), [2, 1, 3]);
        assert!(Words::new("a\nb").is_none());
    }
}
