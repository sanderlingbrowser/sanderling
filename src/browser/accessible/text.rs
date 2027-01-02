//! Text as assistive programs want it: in pieces with the length of every character, so that they
//! can read it by letters, words and lines, and know where the cursor is.

use servo::accesskit::{Node, Role, TextDirection};
use unicode_segmentation::UnicodeSegmentation;

/// Characters are told by a number from 0 to 255 in some places.
const LONGEST: usize = 255;

/// A piece of a text on one line.
#[derive(Debug, PartialEq)]
pub struct Run<'a> {
    pub text: &'a str,
    /// Where it starts, in characters as pages count them, which are those of Unicode.
    pub start: usize,
    /// Whether the line goes on in the next piece.
    pub goes_on: bool,
}

/// What a user takes for one character.
fn letters(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true).flat_map(|letter| {
        // Someone can put any number of accents on a letter.
        let is_long = letter.len() > LONGEST;
        let parts = is_long.then(|| letter.split("").filter(|part| !part.is_empty()));
        parts
            .into_iter()
            .flatten()
            .chain((!is_long).then_some(letter))
    })
}

/// There is always one, and after a line break another, where the cursor can be.
pub fn runs(text: &str) -> Vec<Run<'_>> {
    let mut runs = Vec::new();
    let (mut from, mut start) = (0, 0);
    let (mut at, mut count, mut characters) = (0, 0, 0);
    for letter in letters(text) {
        at += letter.len();
        count += 1;
        characters += letter.chars().count();
        let is_line = letter.ends_with('\n');
        if is_line || count == LONGEST {
            runs.push(Run {
                text: &text[from..at],
                start,
                goes_on: !is_line,
            });
            (from, start, count) = (at, characters, 0);
        }
    }
    if from < text.len() || !matches!(runs.last(), Some(Run { goes_on: true, .. })) {
        runs.push(Run {
            text: &text[from..],
            start,
            goes_on: false,
        });
    } else if let Some(last) = runs.last_mut() {
        last.goes_on = false;
    }
    runs
}

pub fn node(run: &Run<'_>) -> Node {
    let mut node = Node::new(Role::TextRun);
    node.set_text_direction(TextDirection::LeftToRight);
    set_text(&mut node, run.text);
    node
}

fn set_text(node: &mut Node, text: &str) {
    let lengths: Vec<u8> = letters(text).map(|letter| letter.len() as u8).collect();
    node.set_word_starts(word_starts(text));
    node.set_character_lengths(lengths);
    node.set_value(text);
}

/// Nothing else comes on the line of this piece.
pub fn end_line(node: &mut Node) {
    let text = format!("{}\n", node.value().unwrap_or_default());
    set_text(node, &text);
}

fn word_starts(text: &str) -> Vec<u8> {
    let mut words = text
        .unicode_word_indices()
        .map(|(place, _)| place)
        .peekable();
    let (mut starts, mut at) = (Vec::new(), 0);
    for (index, letter) in letters(text).enumerate() {
        while words.next_if(|word| *word < at).is_some() {}
        if words.next_if_eq(&at).is_some() {
            starts.push(index as u8);
        }
        at += letter.len();
    }
    starts
}

/// The piece that a position is in, and how many letters are before it there.
pub fn position(runs: &[Run<'_>], character: usize) -> (usize, usize) {
    let index = runs
        .iter()
        .rposition(|run| run.start <= character)
        .unwrap_or(0);
    let Some(run) = runs.get(index) else {
        return (0, 0);
    };
    let mut left = character - run.start.min(character);
    let before = letters(run.text).take_while(|letter| {
        let length = letter.chars().count();
        let fits = length <= left;
        left = left.saturating_sub(length);
        fits
    });
    (index, before.count())
}

/// The way back: how many characters come before that many letters.
pub fn characters_before(text: &str, count: usize) -> usize {
    letters(text)
        .take(count)
        .map(|letter| letter.chars().count())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_is_a_piece() {
        let runs = runs("one\n\ntwo\n");
        let texts: Vec<_> = runs.iter().map(|run| (run.text, run.start)).collect();
        assert_eq!(texts, [("one\n", 0), ("\n", 4), ("two\n", 5), ("", 9)]);
        assert!(runs.iter().all(|run| !run.goes_on));
    }

    #[test]
    fn nothing_is_a_piece_too() {
        assert_eq!(runs("").len(), 1);
    }

    #[test]
    fn long_lines_go_on() {
        let text = "é".repeat(600);
        let runs = runs(&text);
        let lengths: Vec<_> = runs.iter().map(|run| (run.start, run.goes_on)).collect();
        assert_eq!(lengths, [(0, true), (255, true), (510, false)]);
        assert_eq!(super::runs(&"a".repeat(255)).len(), 1);
    }

    #[test]
    fn positions_go_there_and_back() {
        // A family is one letter of seven characters.
        let text = "a👨‍👩‍👧‍👦b\nc";
        let runs = runs(text);
        assert_eq!(position(&runs, 0), (0, 0));
        assert_eq!(position(&runs, 8), (0, 2));
        assert_eq!(position(&runs, 3), (0, 1));
        assert_eq!(position(&runs, 10), (1, 0));
        assert_eq!(position(&runs, 11), (1, 1));
        assert_eq!(position(&runs, 99), (1, 1));
        assert_eq!(characters_before(runs[0].text, 2), 8);
    }

    #[test]
    fn too_many_accents() {
        let text = format!("a{}", "\u{301}".repeat(400));
        let runs = runs(&text);
        let node = node(&runs[0]);
        let total: usize = node
            .character_lengths()
            .iter()
            .map(|length| *length as usize)
            .sum();
        assert_eq!(total, runs[0].text.len());
        assert_eq!(
            runs.iter().map(|run| run.text.len()).sum::<usize>(),
            text.len()
        );
    }

    #[test]
    fn words() {
        assert_eq!(word_starts("Hello, big world"), [0, 7, 11]);
    }
}
