/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::Range;

use icu_segmenter::LineSegmenter;
use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use servo_base::text::Utf8CodeUnits;
use smallvec::SmallVec;

pub(crate) struct LineBreaker {
    linebreaks: SmallVec<[Utf8CodeUnits; 8]>,
    current_linebreak_offset: usize,
    /// Whether or not the line breaker should include a break at this starting index.
    additional_break_at_start: Option<Utf8CodeUnits>,
}

/// Sanderling: UAX #14 exact line-breaking fast path for pure-ASCII strings under
/// `word_option == Normal` and `strictness != Anywhere`. Handles `[A-Za-z0-9_]` words,
/// spaces `' '`, numeric infix `. , :` between ASCII digits (LB25: `NU IS × NU`), and
/// clause/sentence punctuation `. , : ; ! ?` appearing strictly between a word byte and
/// a space or end-of-string (LB13 + LB7 + LB18 + LB3). Under these rules break
/// opportunities occur exclusively after a space run before a word byte, plus at
/// end-of-string. Returns `None` for any other byte or context to fall back to ICU.
#[inline]
fn try_ascii_fast_linebreaks(bytes: &[u8]) -> Option<SmallVec<[Utf8CodeUnits; 8]>> {
    let mut linebreaks = SmallVec::new();
    let len = bytes.len();
    let mut i = 0;
    let mut prev_was_space = false;
    let mut prev_was_word = false;
    let mut prev_was_digit = false;
    while i < len {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' {
            if prev_was_space {
                linebreaks.push(Utf8CodeUnits(i as u32));
            }
            prev_was_space = false;
            prev_was_word = true;
            prev_was_digit = b.is_ascii_digit();
        } else if b == b' ' {
            prev_was_space = true;
            prev_was_word = false;
            prev_was_digit = false;
        } else if matches!(b, b'.' | b',' | b':' | b';' | b'!' | b'?') &&
            ((prev_was_word && (i + 1 == len || bytes[i + 1] == b' ')) ||
                (matches!(b, b'.' | b',' | b':') &&
                    prev_was_digit &&
                    i + 1 < len &&
                    bytes[i + 1].is_ascii_digit()))
        {
            prev_was_space = false;
            prev_was_word = false;
            prev_was_digit = false;
        } else {
            return None;
        }
        i += 1;
    }
    linebreaks.push(Utf8CodeUnits(len as u32));
    Some(linebreaks)
}

impl LineBreaker {
    pub(crate) fn new(string: &str, options: LineBreakOptions<'_>) -> Self {
        let linebreaks = if string.is_empty() {
            SmallVec::new()
        } else if string.is_ascii() {
            let allow_ascii_fast_path =
                options.strictness != Some(LineBreakStrictness::Anywhere) &&
                    matches!(options.word_option, None | Some(LineBreakWordOption::Normal));
            if allow_ascii_fast_path &&
                let Some(fast) = try_ascii_fast_linebreaks(string.as_bytes())
            {
                fast
            } else {
                // Sanderling: pure-ASCII strings never contain Southeast Asian complex scripts,
                // so use the `const fn` non-complex segmenter and Latin-1 byte iterator to avoid
                // LSTM model setup and UTF-8 decoding overhead.
                LineSegmenter::new_for_non_complex_scripts(options)
                    .segment_latin1(string.as_bytes())
                    .skip(1)
                    .map(|offset| Utf8CodeUnits(offset as u32))
                    .collect()
            }
        } else {
            let line_segmenter = LineSegmenter::new_auto(options);
            // From https://docs.rs/icu_segmenter/1.5.0/icu_segmenter/struct.LineSegmenter.html
            // > For consistency with the grapheme, word, and sentence segmenters, there is always a
            // > breakpoint returned at index 0, but this breakpoint is not a meaningful line break
            // > opportunity.
            //
            // Skip this first line break opportunity, as it isn't interesting to us.
            line_segmenter
                .segment_str(string)
                .skip(1)
                .map(|offset| Utf8CodeUnits(offset as u32))
                .collect()
        };
        Self {
            linebreaks,
            current_linebreak_offset: 0,
            additional_break_at_start: None,
        }
    }

    pub(crate) fn advance_to_linebreaks_in_range(
        &mut self,
        text_range: Range<Utf8CodeUnits>,
    ) -> &[Utf8CodeUnits] {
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

#[cfg(test)]
mod test {
    use super::*;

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
        assert_eq!(
            linebreaker.linebreaks.as_slice(),
            &[Utf8CodeUnits(4), Utf8CodeUnits(7)]
        );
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
            linebreaker.linebreaks.as_slice(),
            &[Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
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
            linebreaker.linebreaks.as_slice(),
            &[Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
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

    #[test]
    fn test_ascii_fast_path_matches_icu() {
        let cases = [
            "",
            "Item",
            "Home",
            "123",
            "42.5",
            "1,000,000",
            "12:30:00",
            "1.2.3",
            "Buy milk",
            "3 items left",
            "Hello, world!",
            "Are you sure?",
            "News, Politics, Sports.",
            "   abc",
            "abc   ",
            "   ",
            "  abc   def  ",
            "foo:123",
            "Hello !",
            "Hello..",
            "foo-bar",
            "foo/bar",
            "a_b_c 123_456",
        ];
        for options in [
            LineBreakOptions::default(),
            {
                let mut o = LineBreakOptions::default();
                o.strictness = Some(LineBreakStrictness::Normal);
                o.word_option = Some(LineBreakWordOption::Normal);
                o
            },
            {
                let mut o = LineBreakOptions::default();
                o.strictness = Some(LineBreakStrictness::Loose);
                o.word_option = Some(LineBreakWordOption::Normal);
                o
            },
            {
                let mut o = LineBreakOptions::default();
                o.strictness = Some(LineBreakStrictness::Strict);
                o.word_option = Some(LineBreakWordOption::BreakAll);
                o
            },
            {
                let mut o = LineBreakOptions::default();
                o.strictness = Some(LineBreakStrictness::Anywhere);
                o.word_option = Some(LineBreakWordOption::Normal);
                o
            },
        ] {
            for s in cases {
                let expected: Vec<Utf8CodeUnits> = LineSegmenter::new_auto(options)
                    .segment_str(s)
                    .skip(1)
                    .map(|offset| Utf8CodeUnits(offset as u32))
                    .collect();
                let actual = LineBreaker::new(s, options);
                assert_eq!(
                    actual.linebreaks.as_slice(),
                    expected.as_slice(),
                    "mismatch for {s:?} with {options:?}"
                );
            }
        }
    }
}
