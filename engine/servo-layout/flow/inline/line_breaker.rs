/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::LazyCell;
use std::ops::Range;

use icu_segmenter::LineSegmenter;
use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use servo_base::text::Utf8CodeUnits;

pub(crate) struct LineBreaker {
    linebreaks: Vec<Utf8CodeUnits>,
    current_linebreak_offset: usize,
    /// Sanderling: where the last range ended that asked for its breaks.
    last_range_end: Utf8CodeUnits,
    /// Whether or not the line breaker should include a break at this starting index.
    additional_break_at_start: Option<Utf8CodeUnits>,
}

impl LineBreaker {
    pub(crate) fn new(string: &str, options: LineBreakOptions<'_>) -> Self {
        Self {
            linebreaks: find_breaks(string, options),
            current_linebreak_offset: 0,
            last_range_end: Utf8CodeUnits(0),
            additional_break_at_start: None,
        }
    }

    /// Sanderling: finds the breaks inside of a part of the text once more, with other rules. This
    /// has to come before the first of these breaks is used.
    pub(crate) fn replace_breaks_inside(
        &mut self,
        string: &str,
        range: Range<Utf8CodeUnits>,
        options: LineBreakOptions<'_>,
    ) {
        // What is around the part decides about its first and last break, but this is only about
        // those between.
        let breaks: Vec<_> = LineSegmenter::new_auto(options)
            .segment_str(&string[Utf8CodeUnits::to_usize_range(&range)])
            .skip(1)
            .map(|offset| range.start + Utf8CodeUnits(offset as u32))
            .filter(|offset| *offset < range.end)
            .collect();
        let start = self
            .linebreaks
            .partition_point(|offset| *offset <= range.start);
        let end = self
            .linebreaks
            .partition_point(|offset| *offset < range.end);
        self.linebreaks.splice(start..end.max(start), breaks);
    }

    /// Sanderling: whether there is a break before the characters for the direction that come right
    /// before `start`. Boxes with `unicode-bidi`, as all `<li>` are, have some around them which
    /// belong to no text, so nobody else asks for the break.
    pub(crate) fn has_break_before_direction_marks(
        &self,
        string: &str,
        start: Utf8CodeUnits,
    ) -> bool {
        let before = &string[Utf8CodeUnits::to_usize_range(&(self.last_range_end.min(start)..start))];
        let marks = before.len() -
            before
                .trim_end_matches(|character| {
                    matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
                })
                .len();
        if marks == 0 {
            return false;
        }
        let first_mark = start - Utf8CodeUnits(marks as u32);
        let index = self
            .linebreaks
            .partition_point(|offset| *offset < first_mark);
        self.linebreaks.get(index).is_some_and(|offset| *offset < start)
    }

    pub(crate) fn advance_to_linebreaks_in_range(
        &mut self,
        text_range: Range<Utf8CodeUnits>,
    ) -> &[Utf8CodeUnits] {
        self.last_range_end = text_range.end;
        let linebreaks_in_range = self.linebreaks_in_range_after_current_offset(text_range);
        self.current_linebreak_offset = linebreaks_in_range.end;
        &self.linebreaks[linebreaks_in_range]
    }

    fn linebreaks_in_range_after_current_offset(
        &self,
        text_range: Range<Utf8CodeUnits>,
    ) -> Range<usize> {
        assert!(text_range.start <= text_range.end);

        let mut linebreaks_range = self.current_linebreak_offset..self.linebreaks.len();

        while self.linebreaks[linebreaks_range.start] < text_range.start &&
            linebreaks_range.len() > 1
        {
            linebreaks_range.start += 1;
        }

        let mut ending_linebreak_index = linebreaks_range.start;
        while self.linebreaks[ending_linebreak_index] < text_range.end &&
            ending_linebreak_index < self.linebreaks.len() - 1
        {
            ending_linebreak_index += 1;
        }
        linebreaks_range.end = ending_linebreak_index;
        linebreaks_range
    }

    pub(crate) fn set_additional_break_at_start(&mut self, index: Utf8CodeUnits) {
        debug_assert!(self.additional_break_at_start.is_none());
        self.additional_break_at_start = Some(index);
    }

    pub(crate) fn take_additional_break_at_start(&mut self) -> Option<Utf8CodeUnits> {
        self.additional_break_at_start.take()
    }
}

/// All the places where a line may end, with the end of the text.
///
/// Sanderling: most text consists of words of plain letters, and there is always a break between two
/// of them. So only what is between such breaks is looked at with all the rules of Unicode, and only
/// if there is something else in it than letters, and a comma or full stop at the end of a word.
/// Those of most European languages count as letters, and an apostrophe between two of them, too.
fn find_breaks(string: &str, options: LineBreakOptions<'_>) -> Vec<Utf8CodeUnits> {
    let has_usual_rules = options.strictness != Some(LineBreakStrictness::Anywhere) &&
        matches!(
            options.word_option,
            None | Some(LineBreakWordOption::Normal)
        );
    // Making one takes a while, and most text does not need it.
    let segmenter = LazyCell::new(|| LineSegmenter::new_auto(options));
    let mut breaks = Vec::new();
    let add_all_breaks = |breaks: &mut Vec<Utf8CodeUnits>, range: Range<usize>| {
        // From https://docs.rs/icu_segmenter/1.5.0/icu_segmenter/struct.LineSegmenter.html
        // > For consistency with the grapheme, word, and sentence segmenters, there is always a
        // > breakpoint returned at index 0, but this breakpoint is not a meaningful line break
        // > opportunity.
        //
        // Skip this first line break opportunity, as it isn't interesting to us.
        let start = range.start;
        breaks.extend(
            segmenter
                .segment_str(&string[range])
                .skip(1)
                .map(|offset| Utf8CodeUnits((start + offset) as u32)),
        );
    };
    if !has_usual_rules {
        add_all_breaks(&mut breaks, 0..string.len());
        return breaks;
    }

    let bytes = string.as_bytes();
    let letter_at = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_alphabetic);
    let is_sign = |byte: u8| matches!(byte, b',' | b'.');
    // How many bytes the letter takes that begins here, if it is one. All from U+00C0 to U+027F are
    // but for two signs.
    let letter_length = |index: usize| match bytes.get(index) {
        Some(byte) if byte.is_ascii_alphabetic() => 1,
        Some(0xC3) if !matches!(bytes[index + 1], 0x97 | 0xB7) => 2,
        Some(0xC4..=0xC9) => 2,
        _ => 0,
    };
    // The part since the last break that is sure, and whether there are only plain words in it.
    let mut start = 0;
    let mut is_plain = true;
    // Parts that have to be looked at.
    let mut waiting = 0..0;
    let mut index = 0;
    while index < bytes.len() {
        let word = index;
        loop {
            let length = letter_length(index);
            index += length;
            if length == 0 {
                let is_inside_word = index > word &&
                    bytes[index..].starts_with("\u{2019}".as_bytes()) &&
                    letter_length(index + 3) > 0;
                if !is_inside_word {
                    break;
                }
                index += 3;
            }
        }
        let mut ends_plainly = index > word;
        if ends_plainly && index < bytes.len() && is_sign(bytes[index]) {
            index += 1;
        }
        if bytes.get(index).is_some_and(|byte| *byte != b' ') || index == word {
            is_plain = false;
            while bytes.get(index).is_some_and(|byte| *byte != b' ') {
                index += 1;
            }
            ends_plainly = index > word &&
                (letter_at(index - 1) ||
                    is_sign(bytes[index - 1]) && index - 1 > word && letter_at(index - 2));
        }
        while bytes.get(index) == Some(&b' ') {
            index += 1;
        }
        let is_end = index == bytes.len();
        if !is_end && !(ends_plainly && letter_length(index) > 0) {
            is_plain = false;
            continue;
        }
        if is_plain {
            add_all_breaks_if_any(&mut waiting, |range| add_all_breaks(&mut breaks, range));
            breaks.push(Utf8CodeUnits(index as u32));
        } else if waiting.is_empty() {
            waiting = start..index;
        } else {
            waiting.end = index;
        }
        start = index;
        is_plain = true;
    }
    add_all_breaks_if_any(&mut waiting, |range| add_all_breaks(&mut breaks, range));
    breaks
}

fn add_all_breaks_if_any(waiting: &mut Range<usize>, add: impl FnOnce(Range<usize>)) {
    if !waiting.is_empty() {
        add(std::mem::take(waiting));
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn plain_words_break_as_the_rules_say() {
        const PIECES: [&str; 36] = [
            "a", "b", "Zed", "word", " ", " ", " ", "  ", ",", ".", "!", "?", "(", ")", "\"", "'",
            "-", "/", "%", "1", "23", "\n", "\t", "é", "“", "”", "中", "。", "\u{301}", "\u{200B}",
            "\u{A0}", "’", "à", "œ", "×", "«",
        ];
        let mut state = 1u32;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % below
        };
        for round in 0..200_000 {
            // Some have mostly plain words.
            let kinds = if round % 2 == 0 { PIECES.len() } else { 12 };
            let text: String = (0..random(14)).map(|_| PIECES[random(kinds)]).collect();
            for strictness in [
                LineBreakStrictness::Loose,
                LineBreakStrictness::Normal,
                LineBreakStrictness::Strict,
                LineBreakStrictness::Anywhere,
            ] {
                let mut options = LineBreakOptions::default();
                options.strictness = Some(strictness);
                let expected: Vec<_> = LineSegmenter::new_auto(options)
                    .segment_str(&text)
                    .skip(1)
                    .map(|offset| Utf8CodeUnits(offset as u32))
                    .collect();
                assert_eq!(find_breaks(&text, options), expected, "{text:?}");
            }
        }
    }

    fn linebreaks_in_range_after_current_offset(
        linebreaker: &LineBreaker,
        range: Range<u32>,
    ) -> Range<usize> {
        linebreaker.linebreaks_in_range_after_current_offset(
            Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end),
        )
    }

    #[test]
    fn test_linebreaker_ranges() {
        let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
        assert_eq!(linebreaker.linebreaks, [Utf8CodeUnits(4), Utf8CodeUnits(7)]);
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        // The last linebreak should not be included for the text range we are interested in.
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..1
        );

        let linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks,
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..2
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..9),
            0..2
        );

        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 4..9),
            0..2
        );

        std::panic::catch_unwind(|| {
            let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
            linebreaks_in_range_after_current_offset(&linebreaker, 5..2);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }

    fn advance_to_linebreaks_in_range(
        linebreaker: &mut LineBreaker,
        range: Range<u32>,
    ) -> &[Utf8CodeUnits] {
        linebreaker
            .advance_to_linebreaks_in_range(Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end))
    }

    #[test]
    fn test_linebreaker_stateful_advance() {
        let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks,
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..7) ==
                &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 8..9).is_empty());

        // We've already advanced, so a range from the beginning shouldn't affect things.
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 0..9).is_empty());

        linebreaker.current_linebreak_offset = 0;

        // Sending a value out of range shouldn't break things.
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..999) ==
                &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );

        linebreaker.current_linebreak_offset = 0;

        std::panic::catch_unwind(|| {
            let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
            advance_to_linebreaks_in_range(&mut linebreaker, 2..0);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }
}
