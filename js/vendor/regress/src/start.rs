//! Where a match can begin, for texts of bytes and of 16-bit units: what is certain not to is passed over fast.

use crate::codepointset::CodePointSet;
use crate::ir::{self, AnchorType, Node};
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;
use core::simd::{Mask, Simd, cmp::SimdPartialEq};

/// What is known of the places where a match begins.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// Only at the start of the text.
    pub anchored: bool,
    /// Only at the start of a line.
    pub(crate) line: bool,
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

    /// What a match of `n` begins with; none if that takes nothing from the text. And whether it may take nothing, so that what comes after `n` is as
    /// good.
    fn of_node(n: &Node) -> (Option<Self>, bool) {
        let one = |first| (Some(first), false);
        match n {
            Node::Empty | Node::Anchor { .. } | Node::WordBoundary { .. } | Node::LookaroundAssertion { .. } => (None, true),
            Node::Char { c } => one(match u8::try_from(*c) {
                Ok(c) if c.is_ascii() => Self::Text(Vec::from([c])),
                _ => Self::Set(0),
            }),
            Node::CharSet(chars) => one(Self::of(chars.iter().copied())),
            Node::Bracket(b) if b.invert => one(Self::of_points(&b.cps.inverted())),
            Node::Bracket(b) => one(Self::of_points(&b.cps)),
            Node::CaptureGroup { contents, .. } => Self::of_node(contents),
            Node::Cat(nodes) => {
                let mut all: Option<Self> = None;
                for (i, n) in nodes.iter().enumerate() {
                    let (first, empty) = Self::of_node(n);
                    let alone = all.is_none();
                    all = match (all, first) {
                        (Some(all), Some(first)) => Some(all.or(first)),
                        (all, first) => all.or_else(|| first),
                    };
                    if empty {
                        continue;
                    }
                    if let (true, Node::Char { .. }, Some(Self::Text(text))) = (alone, n, &mut all) {
                        // A text that comes from one character is all of it.
                        text.extend(nodes[i + 1..].iter().map_while(|n| match n {
                            Node::Char { c } => u8::try_from(*c).ok().filter(u8::is_ascii),
                            _ => None,
                        }));
                    }
                    return (all, false);
                }
                (all, true)
            }
            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
                let (first, empty) = Self::of_node(loopee);
                (first, empty || quant.min == 0)
            }
            Node::Alt(left, right) => {
                let ((left, no_left), (right, no_right)) = (Self::of_node(left), Self::of_node(right));
                let first = match (left, right) {
                    (Some(left), Some(right)) => Some(left.or(right)),
                    (left, right) => left.or(right),
                };
                (first, no_left || no_right)
            }
            _ => one(Self::Any),
        }
    }

    /// The same for a whole pattern, which may also match nothing at any place.
    fn of_pattern(n: &Node) -> Self {
        match Self::of_node(n) {
            (Some(first), false) => first,
            _ => Self::Any,
        }
    }
}

/// A byte or a 16-bit unit of a text.
pub trait Unit: Copy + Into<u32> {
    /// Whether what is not ASCII may be anywhere in a character, rather than a character.
    const PARTS: bool;

    /// Where the ASCII `unit` is first.
    fn find(units: &[Self], unit: u8) -> Option<usize>;

    /// Where one of these ASCII units is first.
    fn find_few(units: &[Self], few: [u8; 3]) -> Option<usize>;
}

impl Unit for u8 {
    const PARTS: bool = true;

    fn find(units: &[Self], unit: u8) -> Option<usize> {
        memchr::memchr(unit, units)
    }

    fn find_few(units: &[Self], [a, b, c]: [u8; 3]) -> Option<usize> {
        memchr::memchr3(a, b, c, units)
    }
}

impl Unit for u16 {
    const PARTS: bool = false;

    fn find(units: &[Self], unit: u8) -> Option<usize> {
        find_wide(units, [Self::from(unit)])
    }

    fn find_few(units: &[Self], few: [u8; 3]) -> Option<usize> {
        find_wide(units, few.map(Self::from))
    }
}

/// Whole characters.
impl Unit for u32 {
    const PARTS: bool = false;

    fn find(units: &[Self], unit: u8) -> Option<usize> {
        units.iter().position(|&u| u == Self::from(unit))
    }

    fn find_few(units: &[Self], few: [u8; 3]) -> Option<usize> {
        units.iter().position(|&u| few.iter().any(|&f| u == Self::from(f)))
    }
}

/// Where one of the `few` is first.
#[inline(always)]
fn find_wide<const N: usize>(units: &[u16], few: [u16; N]) -> Option<usize> {
    const AT_ONCE: usize = 16;
    let few_at_once = few.map(Simd::<u16, AT_ONCE>::splat);
    let first_in = |chunk: &[u16; AT_ONCE]| {
        let chunk = Simd::from_array(*chunk);
        few_at_once.iter().fold(Mask::splat(false), |found, unit| found | chunk.simd_eq(*unit)).first_set()
    };
    let (chunks, rest) = units.as_chunks::<AT_ONCE>();
    for (at, chunk) in chunks.iter().enumerate() {
        if let Some(found) = first_in(chunk) {
            return Some(at * AT_ONCE + found);
        }
    }
    match units.last_chunk() {
        _ if rest.is_empty() => None,
        // Some are looked at twice, which is quicker than one after the other.
        Some(last) => first_in(last).map(|found| units.len() - AT_ONCE + found),
        None => rest.iter().position(|unit| few.contains(unit)),
    }
}

impl Start {
    pub fn new(re: &ir::Regex) -> Self {
        Self {
            anchored: Self::begins(&re.node, false),
            line: Self::begins(&re.node, true),
            first: First::of_pattern(&re.node),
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
    use super::Unit;
    use crate::Regex;

    /// Matches by looking at each place on its own, with a lookbehind that hides where the match begins.
    fn slowly(pattern: &str, flags: &str) -> Regex {
        Regex::with_flags(&std::format!("(?:(?=[^])|$|(?=)){pattern}"), flags).expect("a pattern")
    }

    #[test]
    fn wide_units_are_found_where_they_are_first() {
        for len in 0..70 {
            for at in 0..=len {
                let mut units = vec![0x10Du16; len];
                // Another one after it changes nothing.
                units.iter_mut().skip(at).step_by(7).for_each(|unit| *unit = 13);
                let first = (at < len).then_some(at);
                assert_eq!(u16::find_few(&units, *b"\n\r\n"), first);
                assert_eq!(u16::find(&units, b'\r'), first);
                assert_eq!(u16::find(&units, b'\n'), None);
            }
        }
    }

    #[test]
    fn finds_the_same_matches() {
        let patterns = [
            "^!#(if|else)\\b", "^a", "a^b", "^", "$", "^$", "^\\s+", "abc", "ab?c", "a+b", "(?:ab|ac)d", "(ab)c", "(?:a|b)c", "(?:a|^)b", "[^a]b", "[a\\u00e9]", "\\u00e9", "\\bx", "(?<=a)b", "(?!a)[ab]", "(?:)a", "a{0,2}b", "(?:ab){2}", ".",
            "\\n^b", "(^|x)a", "(?:^a|^b)", "\\1(a)", "k", "\\u017f", "[^\\x00-\\x7f]", "(?:a|b*)c", "\\r?\\n",
            "a?b", "(a)?(b|c)", "(\\\\)?(?:ab|a)", "a*", "a*$", "(?:a|)b", "(?:|a)", "(?:a?|b)c", "(?:a?b?)+c", "(a?)\\1b", "(?:^|x)a?b", "(?:\\b|a)b", "\\u00e9?a", "(?:a?bc|a)", "a??b", "(?:a|b?)$", "x{0}a", "(?=a)a?b?",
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
