use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use j8framework::ScriptText;
use j8lockfree::OnceBox;

use crate::jit::Shelf;

const MARK_EVERY: usize = 4096;

/// The text of a script, shared by all of its functions.
pub(crate) struct Script {
    pub(crate) text: ScriptText,
    lines: OnceBox<Lines>,
    /// For its machine code.
    pub(crate) shelf: Option<Arc<dyn Shelf>>,
    /// For that of the pages after this one, if this is the first with the script: see [`MachineJob::for_later`](crate::MachineJob::for_later).
    pub(crate) later: Option<Arc<dyn Shelf>>,
}

struct Lines {
    starts: Vec<u32>,
    marks: Vec<(u32, u32)>,
}

impl Script {
    pub(crate) fn new(text: ScriptText, shelf: Option<Arc<dyn Shelf>>) -> Self {
        let (shelf, later) = if shelf.as_ref().is_some_and(|shelf| !shelf.keeps()) { (None, shelf) } else { (shelf, None) };
        Self { shelf, later, text, lines: OnceBox::default() }
    }

    pub(crate) fn part(&self, range: core::ops::Range<u32>) -> Option<Box<str>> {
        self.text.read().get(range.start as usize..range.end as usize).map(Into::into)
    }

    fn lines(&self) -> &Lines {
        self.lines.get_or_init(|| Lines::of(&self.text.read()))
    }

    pub(crate) fn locate(&self, at: u32) -> (u32, u32) {
        let lines = self.lines();
        let at = (at as usize).min(self.text.len());
        let line = lines.starts.partition_point(|&s| s as usize <= at);
        let start = lines.starts[line.saturating_sub(1)] as usize;
        let column = {
            let text = self.text.read();
            lines.units(&text, at) - lines.units(&text, start) + 1
        };
        (u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(column).unwrap_or(u32::MAX))
    }

    pub(crate) fn offset(&self, line: u32, column: u32) -> u32 {
        let lines = self.lines();
        let i = line.max(1) as usize - 1;
        let Some(&start) = lines.starts.get(i) else { return u32::try_from(self.text.len()).unwrap_or(u32::MAX) };
        let text = self.text.read();
        let start = start as usize;
        let end = lines.starts.get(i + 1).map_or(self.text.len(), |&s| s as usize);
        let want = lines.units(&text, start) + column.saturating_sub(1) as usize;
        let (mark, units) = lines.marks[lines.marks.partition_point(|&(_, u)| u as usize <= want) - 1];
        if mark as usize >= end {
            return u32::try_from(end).unwrap_or(u32::MAX);
        }
        let (mut at, mut units) = if (mark as usize) < start { (start, lines.units(&text, start)) } else { (mark as usize, units as usize) };
        for c in text[at..end].chars() {
            if units >= want {
                break;
            }
            units += c.len_utf16();
            at += c.len_utf8();
        }
        u32::try_from(at).unwrap_or(u32::MAX)
    }
}

impl Lines {
    fn of(text: &str) -> Self {
        let mut starts = alloc::vec![0];
        let mut marks = alloc::vec![(0, 0)];
        let bytes = text.as_bytes();
        let position = |at: usize| u32::try_from(at).unwrap_or(u32::MAX);
        let (mut at, mut units) = (0, 0);
        while at < bytes.len() {
            let end = text.ceil_char_boundary(at + MARK_EVERY);
            let piece = &bytes[at..end];
            for i in memchr::memchr3_iter(b'\n', b'\r', 0xE2, piece) {
                match bytes[at + i..] {
                    [b'\r', b'\n', ..] => {}
                    [b'\n' | b'\r', ..] => starts.push(position(at + i + 1)),
                    [_, 0x80, 0xA8 | 0xA9, ..] => starts.push(position(at + i + 3)),
                    _ => {}
                }
            }
            // A character is one unit, or two when it takes four bytes
            units += piece.iter().map(|&b| usize::from(!(0x80..0xC0).contains(&b)) + usize::from(b >= 0xF0)).sum::<usize>();
            at = end;
            if at < bytes.len() {
                marks.push((position(at), position(units)));
            }
        }
        Self { starts, marks }
    }

    fn units(&self, text: &str, at: usize) -> usize {
        let (mark, units) = self.marks[self.marks.partition_point(|&(m, _)| m as usize <= at) - 1];
        units as usize + text.get(mark as usize..at).map_or(0, |s| s.encode_utf16().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_columns_count_utf16_units_across_checkpoints() {
        let mut text = alloc::string::String::from("a\r\nb\u{2028}c\n");
        text.push_str(&"x".repeat(5000));
        text.push_str("\u{1F600}yz\n");
        let script = Script::new(text.as_str().into(), None);
        let at = |needle: &str| u32::try_from(text.find(needle).expect("in the text")).expect("a short text");
        assert_eq!(script.locate(at("b")), (2, 1));
        assert_eq!(script.locate(at("c")), (3, 1));
        assert_eq!(script.locate(at("y")), (4, 5003));
        assert_eq!(script.offset(4, 5003), at("y"));
        assert_eq!(script.offset(2, 1), at("b"));
        assert_eq!(script.offset(9, 1), u32::try_from(text.len()).expect("a short text"));
    }
}
