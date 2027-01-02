/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what a page and the browser say to each other about spelling, and which
//! parts of a text are words worth looking up.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Longer words are never looked up.
pub const LONGEST_WORD: usize = 60;
/// How many words a page may ask about at once.
pub const MOST_WORDS: usize = 2000;
/// Abbreviations up to this length are not in dictionaries.
const LONGEST_ABBREVIATION: usize = 5;

/// What the browser says about words that a page has asked about.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum SpellingAnswer {
    /// Spelling is not checked now.
    Off,
    /// For each word whether it is misspelled.
    Misspelled(Vec<bool>),
}

/// Whether a page may ask about these words.
pub fn may_ask(words: &[String]) -> bool {
    words.len() <= MOST_WORDS && words.iter().all(|word| word.len() <= LONGEST_WORD)
}

/// A word in a text, with where it is in the three ways of counting that are needed.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub bytes: Range<usize>,
    pub characters: Range<u32>,
    pub utf16: Range<u32>,
}

#[derive(Clone, Copy, Default)]
struct Place {
    byte: usize,
    character: u32,
    utf16: u32,
}

impl Place {
    fn pass(&mut self, character: char) {
        self.byte += character.len_utf8();
        self.character += 1;
        self.utf16 += character.len_utf16() as u32;
    }

    /// Goes over a text without looking at each character.
    fn jump(&mut self, text: &str) {
        let starts = text.bytes().filter(|byte| byte & 0xc0 != 0x80).count() as u32;
        let pairs = text.bytes().filter(|byte| *byte >= 0xf0).count() as u32;
        self.byte += text.len();
        self.character += starts;
        self.utf16 += starts + pairs;
    }
}

pub fn is_apostrophe(character: char) -> bool {
    matches!(character, '\'' | '’')
}

/// Whether this is part of a word, if it is next to a letter.
pub fn is_in_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || is_combining(character)
}

fn is_combining(character: char) -> bool {
    matches!(character, '\u{300}'..='\u{36f}')
}

/// The words in `part` of a text that a dictionary may know. Addresses, names of files, tags, code
/// and abbreviations are left out.
pub fn words(text: &str, part: Range<usize>) -> Vec<Word> {
    let mut found = Vec::new();
    let mut place = Place::default();
    place.jump(&text[..part.start]);
    // What is between spaces.
    for chunk in text[part].split_inclusive(char::is_whitespace) {
        let end = chunk.trim_end();
        if !is_code(end) {
            words_in_chunk(end, place, &mut found);
        }
        place.jump(chunk);
    }
    found
}

fn is_code(chunk: &str) -> bool {
    if chunk.contains(['@', '\\', '_', '#', '=', '<', '>', '{', '}', '~', '|'])
        || chunk.contains("://")
        || chunk.starts_with('/')
    {
        return true;
    }
    // A point or a colon between letters, as in "example.com", but not "etc.)".
    let mut before = None;
    let mut characters = chunk.chars().peekable();
    while let Some(character) = characters.next() {
        if matches!(character, '.' | ':')
            && before.is_some_and(char::is_alphanumeric)
            && characters.peek().is_some_and(|next| next.is_alphanumeric())
        {
            return true;
        }
        before = Some(character);
    }
    false
}

fn words_in_chunk(chunk: &str, mut place: Place, found: &mut Vec<Word>) {
    let mut start: Option<Place> = None;
    let mut characters = chunk.chars().peekable();
    while let Some(character) = characters.next() {
        let belongs = is_in_word(character)
            || (start.is_some()
                && is_apostrophe(character)
                && characters.peek().is_some_and(|next| next.is_alphabetic()));
        if belongs {
            start.get_or_insert(place);
        } else if let Some(start) = start.take() {
            add_word(start, place, found);
        }
        place.pass(character);
    }
    if let Some(start) = start {
        add_word(start, place, found);
    }
}

fn add_word(start: Place, end: Place, found: &mut Vec<Word>) {
    if end.byte - start.byte <= LONGEST_WORD {
        found.push(Word {
            bytes: start.byte..end.byte,
            characters: start.character..end.character,
            utf16: start.utf16..end.utf16,
        });
    }
}

/// Whether a dictionary can say anything about this word.
pub fn is_worth_a_look(word: &str) -> bool {
    let letters = || word.chars().filter(|character| character.is_alphabetic());
    if letters().count() < 2 || word.chars().any(char::is_numeric) {
        return false;
    }
    // Other scripts need other dictionaries.
    let is_latin = |character: char| {
        character.is_ascii_alphabetic()
            || matches!(character, '\u{c0}'..='\u{24f}' | '\u{1e00}'..='\u{1eff}')
    };
    if !letters().all(is_latin) {
        return false;
    }
    let stem = word.split(is_apostrophe).next().unwrap_or(word);
    let is_all_capitals = stem.chars().all(char::is_uppercase);
    if is_all_capitals {
        return stem.chars().count() > LONGEST_ABBREVIATION;
    }
    // Names such as "GitHub" and "iPhone".
    !stem.chars().skip(1).any(char::is_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&str> {
        words(text, 0..text.len())
            .into_iter()
            .map(|word| &text[word.bytes])
            .filter(|word| is_worth_a_look(word))
            .collect()
    }

    #[test]
    fn finds_words() {
        assert_eq!(
            found("Hello, (wrold)! I don't 'quote' it’s well-known etc. and/or"),
            [
                "Hello", "wrold", "don't", "quote", "it’s", "well", "known", "etc", "and", "or"
            ]
        );
    }

    #[test]
    fn leaves_out_what_is_no_prose() {
        let text = "see https://example.com/abc or me@exmaple.com in C:\\foo /usr/bni #tga snake_case \
            file.txt 3rd x2 GitHub iPhone NASA's API 1,000km Привет 你好 <div> a";
        assert_eq!(found(text), ["see", "or", "in"]);
    }

    #[test]
    fn keeps_shouted_words() {
        assert_eq!(found("DEFINATELY NOT"), ["DEFINATELY"]);
    }

    #[test]
    fn counts_in_three_ways() {
        let text = "é😀 wrold";
        let words = words(text, 0..text.len());
        let last = words.last().unwrap();
        assert_eq!(&text[last.bytes.clone()], "wrold");
        assert_eq!(last.characters, 3..8);
        assert_eq!(last.utf16, 4..9);
    }

    #[test]
    fn looks_at_a_part() {
        let text = "ünder teh tree";
        let start = text.find("teh").unwrap();
        let words = words(text, start..start + 3);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].characters, 6..9);
        assert_eq!(&text[words[0].bytes.clone()], "teh");
    }

    #[test]
    fn limits_questions() {
        assert!(may_ask(&["word".into()]));
        assert!(!may_ask(&["a".repeat(LONGEST_WORD + 1)]));
        assert!(!may_ask(&vec![String::new(); MOST_WORDS + 1]));
    }
}
