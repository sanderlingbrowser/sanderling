//! Where a match can begin, for texts of bytes and of 16-bit units: what is certain not to is passed over fast.

use crate::codepointset::CodePointSet;
use crate::ir::{self, AnchorType, Node};
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;

/// What is known of the places where a match begins.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// Only at the start of the text.
    pub anchored: bool,
    /// Only at the start of a line.
    line: bool,
    first: First,
}

/// What a match begins with.
#[derive(Debug, Clone, Default, PartialEq)]
enum First {
    #[default]
    Any,
    /// These units, all ASCII; not empty.
    Text(Vec<u8>),
    /// One of these ASCII units, by bit, or any unit that is not ASCII.
    Set(u128),
}

impl First {
    fn of(units: impl IntoIterator<Item = u32>) -> Self {
        Self::Set(units.into_iter().filter(|&c| c < 0x80).fold(0, |set, c| set | 1 << c))
    }

    fn of_points(points: &CodePointSet) -> Self {
        let ascii = points.intervals().iter().take_while(|i| i.first < 0x80);
        Self::of(ascii.flat_map(|i| i.first..=i.last.min(0x7F)))
    }

    fn set(&self) -> Option<u128> {
        match self {
            Self::Any => None,
            Self::Text(text) => Some(1 << text[0]),
            Self::Set(set) => Some(*set),
        }
    }

    fn or(self, other: Self) -> Self {
        match (self.set(), other.set()) {
            _ if self == other => self,
            (Some(a), Some(b)) => Self::Set(a | b),
            _ => Self::Any,
        }
    }

    /// Of a match of `n`; none if that takes nothing from the text and says nothing of what comes after it.
    fn of_node(n: &Node) -> Option<Self> {
        match n {
            Node::Anchor { .. } | Node::WordBoundary { .. } | Node::LookaroundAssertion { .. } => None,
            Node::Char { c } => Some(match u8::try_from(*c) {
                Ok(c) if c.is_ascii() => Self::Text(Vec::from([c])),
                _ => Self::Set(0),
            }),
            Node::CharSet(chars) => Some(Self::of(chars.iter().copied())),
            Node::Bracket(b) if b.invert => Some(Self::of_points(&b.cps.inverted())),
            Node::Bracket(b) => Some(Self::of_points(&b.cps)),
            Node::CaptureGroup { contents, .. } => Self::of_node(contents),
            Node::Cat(nodes) => {
                let mut firsts = nodes.iter();
                let mut first = firsts.by_ref().find_map(Self::of_node)?;
                if let Self::Text(text) = &mut first {
                    // A text that comes from one character is all of it.
                    let whole = nodes.iter().find(|n| Self::of_node(n).is_some());
                    if matches!(whole, Some(Node::Char { .. })) {
                        let more = firsts.map_while(|n| match n {
                            Node::Char { c } => u8::try_from(*c).ok().filter(u8::is_ascii),
                            _ => None,
                        });
                        text.extend(more);
                    }
                }
                Some(first)
            }
            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } if quant.min > 0 => Self::of_node(loopee),
            Node::Alt(left, right) => Some(match (Self::of_node(left), Self::of_node(right)) {
                (Some(left), Some(right)) => left.or(right),
                _ => Self::Any,
            }),
            _ => Some(Self::Any),
        }
    }
}

/// A byte or a 16-bit unit of a text.
pub trait Unit: Copy + Into<u32> {
    /// Whether what is not ASCII may be anywhere in a character, rather than a character.
    const PARTS: bool;

    /// Where the ASCII `unit` is first.
    fn find(units: &[Self], unit: u8) -> Option<usize>;
}

impl Unit for u8 {
    const PARTS: bool = true;

    fn find(units: &[Self], unit: u8) -> Option<usize> {
        memchr::memchr(unit, units)
    }
}

impl Unit for u16 {
    const PARTS: bool = false;

    fn find(units: &[Self], unit: u8) -> Option<usize> {
        const AT_ONCE: usize = 32;
        let unit = Self::from(unit);
        let (chunks, _) = units.as_chunks::<AT_ONCE>();
        // Without an early way out of a chunk it is compared as a whole.
        let without = chunks.iter().take_while(|c| !c.iter().fold(false, |has, &u| has | (u == unit))).count() * AT_ONCE;
        units[without..].iter().position(|&u| u == unit).map(|at| without + at)
    }
}

impl Start {
    pub fn new(re: &ir::Regex) -> Self {
        Self {
            anchored: Self::begins(&re.node, false),
            line: Self::begins(&re.node, true),
            first: First::of_node(&re.node).unwrap_or_default(),
        }
    }

    /// Whether `n` begins at the start of the text or, if `line`, at that of a line.
    fn begins(n: &Node, line: bool) -> bool {
        match n {
            Node::Anchor { anchor_type: AnchorType::StartOfLine, multiline } => *multiline == line,
            Node::Cat(nodes) => nodes.first().is_some_and(|n| Self::begins(n, line)),
            Node::CaptureGroup { contents, .. } => Self::begins(contents, line),
            Node::Alt(left, right) => Self::begins(left, line) && Self::begins(right, line),
            _ => false,
        }
    }

    /// The first place from `at` on where a match may begin, if there is one; `at` is one where a character does.
    pub fn find<U: Unit>(&self, units: &[U], mut at: usize) -> Option<usize> {
        if let (First::Any, false) = (&self.first, self.line) {
            return Some(at);
        }
        loop {
            at += match &self.first {
                First::Any => 0,
                First::Text(text) => U::find(units.get(at..)?, text[0])?,
                First::Set(set) => units.get(at..)?.iter().position(|&u| {
                    let u: u32 = u.into();
                    if u < 0x80 { set >> u & 1 != 0 } else { !U::PARTS || u >= 0xC0 }
                })?,
            };
            if self.fits(units, at) {
                return Some(at);
            }
            at += 1;
            if at > units.len() {
                return None;
            }
        }
    }

    fn fits<U: Unit>(&self, units: &[U], at: usize) -> bool {
        let whole = match &self.first {
            First::Text(text) => units.get(at..at + text.len()).is_some_and(|units| units.iter().zip(text).all(|(&u, &t)| u.into() == u32::from(t))),
            _ => true,
        };
        // In a character of several bytes no line begins; whether one does after it is for the matcher to say.
        let inside = || U::PARTS && units.get(at).is_some_and(|&u| (0x80..0xC0).contains(&u.into()));
        whole && (!self.line || at == 0 || matches!(units[at - 1].into(), 0xA | 0xD | 0x80..) && !inside())
    }
}

#[cfg(test)]
mod tests {
    use crate::Regex;

    /// Matches by looking at each place on its own, with a lookbehind that hides where the match begins.
    fn slowly(pattern: &str, flags: &str) -> Regex {
        Regex::with_flags(&std::format!("(?:(?=[^])|$|(?=)){pattern}"), flags).expect("a pattern")
    }

    #[test]
    fn finds_the_same_matches() {
        let patterns = [
            "^!#(if|else)\\b", "^a", "a^b", "^", "$", "^$", "^\\s+", "abc", "ab?c", "a+b", "(?:ab|ac)d", "(ab)c", "(?:a|b)c", "(?:a|^)b", "[^a]b", "[a\\u00e9]", "\\u00e9", "\\bx", "(?<=a)b", "(?!a)[ab]", "(?:)a", "a{0,2}b", "(?:ab){2}", ".",
            "\\n^b", "(^|x)a", "(?:^a|^b)", "\\1(a)", "k", "\\u017f", "[^\\x00-\\x7f]", "(?:a|b*)c", "\\r?\\n",
        ];
        let texts = ["", "a", "ab", "abc", "!#if x\n!#include\n!#else", "x\na\r\nb\ra", "aab abb acd abd", "caf\u{e9} \u{e9}", "a\u{2028}b\u{2029}a", "K\u{212a}k\u{17f}s", "xx  \n\n a", "abab", "\u{1f600}a\u{1f600}b", "!!#!#if"];
        for pattern in patterns {
            for flags in ["", "i", "m", "im", "s"] {
                let (fast, slow) = (Regex::with_flags(pattern, flags).expect("a pattern"), slowly(pattern, flags));
                for text in texts {
                    let all = |r: &Regex| r.find_iter(text).map(|m| (m.range(), m.captures.clone())).collect::<Vec<_>>();
                    assert_eq!(all(&fast), all(&slow), "/{pattern}/{flags} in {text:?}");
                    let units: Vec<u16> = text.encode_utf16().collect();
                    for from in 0..=units.len() {
                        let all = |r: &Regex| r.find_from_ucs2(&units, from).map(|m| (m.range(), m.captures.clone())).collect::<Vec<_>>();
                        assert_eq!(all(&fast), all(&slow), "/{pattern}/{flags} in the units of {text:?} from {from}");
                    }
                }
            }
        }
    }

    #[test]
    fn finds_units_past_the_first_ones() {
        for at in 0..100 {
            let mut units = [u16::from(b'x'); 100];
            units[at] = u16::from(b'!');
            assert_eq!(<u16 as super::Unit>::find(&units, b'!'), Some(at));
        }
        assert_eq!(<u16 as super::Unit>::find(&[0x2100 | u16::from(b'!'); 70], b'!'), None);
    }
}
