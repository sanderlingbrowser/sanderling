//! Cuts text into the pieces that are spoken and highlighted one after the other.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// After these a sentence usually goes on, although the next word begins with a capital letter.
const SHORT_FORMS: &[&str] = &[
    "adm", "al", "apr", "aug", "capt", "cf", "col", "dec", "dr", "e.g", "est", "feb", "fig", "gen",
    "gov", "hon", "i.e", "jan", "jr", "lt", "maj", "mr", "mrs", "ms", "mt", "no", "nov", "oct",
    "pp", "prof", "rep", "rev", "sen", "sep", "sept", "sgt", "sr", "st", "vs",
];
/// A word alone sounds odd. It is spoken with the sentence after it.
const SHORTEST: usize = 12;
/// In bytes. Longer ones, such as lists without a full stop, are cut: about half a minute of speech.
const LONGEST: usize = 400;

/// The sentences of a paragraph, as byte positions, without the spaces around them. What has
/// nothing to say is left out.
pub(crate) fn split(paragraph: &str) -> Vec<Range<usize>> {
    let mut sentences: Vec<Range<usize>> = Vec::new();
    // Whether the next piece belongs to the last one.
    let mut goes_on = false;
    for (start, piece) in paragraph.split_sentence_bound_indices() {
        let end = start + piece.len();
        match sentences.last_mut().filter(|_| goes_on) {
            Some(last) => last.end = end,
            None => sentences.push(start..end),
        }
        let whole = &paragraph[sentences.last().map_or(start, |last| last.start)..end];
        goes_on = letters(whole) < SHORTEST || ends_with_short_form(whole);
    }
    // A short one at the end goes with the one before it.
    if sentences.len() > 1
        && sentences.last().is_some_and(|last| letters(&paragraph[last.clone()]) < SHORTEST)
    {
        let end = sentences.pop().map_or(0, |last| last.end);
        if let Some(last) = sentences.last_mut() {
            last.end = end;
        }
    }
    sentences.retain(|sentence| letters(&paragraph[sentence.clone()]) > 0);
    for sentence in &mut sentences {
        let text = &paragraph[sentence.clone()];
        let start = sentence.start + text.len() - text.trim_start().len();
        *sentence = start..start + text.trim().len();
    }
    sentences.into_iter().flat_map(|sentence| cut(paragraph, sentence)).collect()
}

/// Cuts what is too long after a comma or the like, or else between words.
fn cut(paragraph: &str, mut rest: Range<usize>) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    while rest.len() > LONGEST {
        let text = &paragraph[rest.clone()];
        let first = &text[..text.floor_char_boundary(LONGEST)];
        let after = |(index, mark): (usize, &str)| index + mark.len();
        // Not too early, or the pieces get very short.
        let length = (first.rmatch_indices([',', ';', ':', '\u{2013}', '\u{2014}']).next())
            .map(after)
            .filter(|length| *length > LONGEST / 2)
            .or_else(|| first.rmatch_indices(char::is_whitespace).next().map(after))
            .unwrap_or(first.len());
        pieces.push(rest.start..rest.start + text[..length].trim_end().len());
        rest.start += length + text[length..].len() - text[length..].trim_start().len();
    }
    pieces.push(rest);
    pieces.retain(|piece| letters(&paragraph[piece.clone()]) > 0);
    pieces
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

fn ends_with_short_form(text: &str) -> bool {
    let Some(text) = text.trim_end().strip_suffix('.') else {
        return false;
    };
    let word = text.rsplit(|c: char| c.is_whitespace() || c == '(').next().unwrap_or(text);
    // Initials, as in "J. Smith" and "U.S. Senate".
    let is_initial = |part: &str| {
        let mut letters = part.chars();
        letters.next().is_some_and(char::is_uppercase) && letters.next().is_none()
    };
    word.split('.').all(is_initial) || SHORT_FORMS.contains(&word.to_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(paragraph: &str) -> Vec<&str> {
        split(paragraph).into_iter().map(|sentence| &paragraph[sentence]).collect()
    }

    #[test]
    fn cuts_after_sentences() {
        assert_eq!(
            texts("  The bird runs along.   Does it ever stop? “It does not,” she said. "),
            ["The bird runs along.", "Does it ever stop?", "“It does not,” she said."]
        );
    }

    #[test]
    fn short_forms_go_on() {
        assert_eq!(
            texts("Dr. Smith met J. Doe of the U.S. Senate on Jan. 5. They talked for hours."),
            ["Dr. Smith met J. Doe of the U.S. Senate on Jan. 5.", "They talked for hours."]
        );
        assert_eq!(
            texts("It costs 3.50 at example.com today."),
            ["It costs 3.50 at example.com today."]
        );
    }

    #[test]
    fn single_words_have_company() {
        assert_eq!(texts("No. That is not how it works."), ["No. That is not how it works."]);
        assert_eq!(texts("That is not how it works. No."), ["That is not how it works. No."]);
        assert_eq!(texts("No."), ["No."]);
    }

    #[test]
    fn cuts_what_is_too_long() {
        for word in ["word ", "word, ", "w\u{f6}rd", "\u{9ce5}"] {
            let text = word.repeat(1000);
            let pieces = texts(&text);
            assert!(pieces.len() > 5);
            assert!(pieces.iter().all(|piece| piece.len() <= LONGEST && piece.trim() == *piece));
            let spoken: usize = pieces.iter().map(|piece| letters(piece)).sum();
            assert_eq!(spoken, letters(&text));
        }
        assert!(texts(&"word, ".repeat(1000)).iter().all(|piece| piece.ends_with(',')));
    }

    #[test]
    fn nothing_to_say() {
        assert!(texts("").is_empty());
        assert!(texts(" * * * ").is_empty());
        assert!(texts("—").is_empty());
    }
}
