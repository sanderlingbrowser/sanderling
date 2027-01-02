use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use j8framework::ValueKind;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use j8framework::{Error, ErrorKind, JsObject, JsStr, JsString, Key, MAX_STRING_LENGTH, ObjectData, ObjectKind, Property, RegExpData, Scope, Slot, SmallStr, StringTooLong, Termination, Units, Value};
use j8framework::{LastMatch, ScopeLocal, Static};

use crate::buffer::Buffers;
use crate::charged::{Charged, Refused};
use crate::string::Strings;
use crate::{Args, Installer};

const FLAGS: &str = "dgimsuvy";

const ENGINE_FLAGS: &str = "imsuv";

const FLAG_PROPERTIES: [(char, &str); 8] = [('d', "hasIndices"), ('g', "global"), ('i', "ignoreCase"), ('m', "multiline"), ('s', "dotAll"), ('u', "unicode"), ('v', "unicodeSets"), ('y', "sticky")];

const MAX_SPLIT: f64 = 4_294_967_295.0;

const SYM_MATCH: usize = 0;

const SYM_MATCH_ALL: usize = 1;

const SYM_REPLACE: usize = 2;

const SYM_SEARCH: usize = 3;

const SYM_SPLIT: usize = 4;

struct Found {
    range: core::ops::Range<usize>,
    groups: Vec<Option<core::ops::Range<usize>>>,
    named: Vec<(String, Option<core::ops::Range<usize>>)>,
}

impl Found {
    /// The bytes a match owns of its own: its captures and its named groups' names.
    fn owns(&self) -> usize {
        let groups = self.groups.capacity() * core::mem::size_of::<Option<core::ops::Range<usize>>>();
        let named = self.named.capacity() * core::mem::size_of::<(String, Option<core::ops::Range<usize>>)>();
        groups + named + self.named.iter().map(|(n, _)| n.capacity()).sum::<usize>()
    }
}

struct Compiled {
    /// The general matcher. For a [`Compiled::plain_syntax`] literal it is made at the first match that needs it, which for most of a page's literals never comes.
    regex: OnceLock<regress::Regex>,
    atom: Option<Box<str>>,
    /// What nearly all searches use; none if the pattern is very long.
    fast: OnceLock<Option<Box<regress::fast::Fast>>>,
    /// Made once a search takes many steps: this one takes none back, and passes over text in bulk.
    dfa: OnceLock<Option<crate::dfa::Dfa>>,
    /// How many searches took many steps, up to [`Self::OFTEN`].
    slow: AtomicU8,
    source: Box<str>,
    flags: u16,
    named: bool,
}

impl Compiled {
    /// The steps a search may take before `dfa` is asked.
    const STEPS: u32 = 8 << 10;
    /// After so many searches that took more, `dfa` is asked first for texts of [`Self::MUCH_TEXT`].
    const OFTEN: u8 = 2;
    const MUCH_TEXT: usize = 1 << 10;
    const SYNTAX: &'static str = "\\^$.|?*+()[]{}/";
    const GLOBAL: u16 = 1;
    const IGNORE_CASE: u16 = 1 << 1;
    const MULTILINE: u16 = 1 << 2;
    const STICKY: u16 = 1 << 3;
    const UNICODE: u16 = 1 << 4;
    const DOT_ALL: u16 = 1 << 5;
    const INDICES: u16 = 1 << 7;
    const UNICODE_SETS: u16 = 1 << 8;

    fn new(regex: Option<regress::Regex>, source: &str, flags: &str) -> Self {
        let bits = Self::bits(flags);
        let atom = (!source.is_empty() && !Self::on(bits, Self::IGNORE_CASE) && !source.contains(|c| Self::SYNTAX.contains(c))).then(|| source.into());
        let dfa = if atom.is_none() { OnceLock::new() } else { OnceLock::from(None) };
        Self { regex: regex.map_or_else(OnceLock::new, OnceLock::from), atom, dfa, fast: OnceLock::new(), slow: AtomicU8::new(0), source: source.into(), flags: bits, named: source.contains("(?<") }
    }

    /// Whether it may have groups that capture: a parenthesis in a class or after a backslash counts too.
    fn captures(&self) -> bool {
        let b = self.source.as_bytes();
        b.iter().enumerate().any(|(i, &c)| c == b'(' && (b.get(i + 1) != Some(&b'?') || b.get(i + 2) == Some(&b'<')))
    }

    fn regex(&self) -> &regress::Regex {
        self.regex.get_or_init(|| {
            let points = Regexps::pattern_points(self.source.bytes().map(u16::from), false);
            regress::Regex::from_unicode(points.into_iter(), Regexps::engine_flags(&Self::text(self.flags)).as_str()).expect("plain syntax, checked by the parser")
        })
    }

    /// Whether the general matcher takes every pattern like this one that is valid (as the parser finds a literal to be), so that making it can wait.
    /// The things it limits or reads in its own way are left out: long or deeply grouped patterns, large counts, named groups, modifiers, Unicode.
    fn plain_syntax(source: &str, flags: &str) -> bool {
        const LONGEST: usize = 1000;
        const MOST_GROUPS: usize = 100;
        const MOST_DIGITS: usize = 4;
        let b = source.as_bytes();
        b.is_ascii()
            && b.len() <= LONGEST
            && !flags.contains(['u', 'v'])
            && b.iter().filter(|&&c| c == b'(').count() <= MOST_GROUPS
            && b.windows(3).all(|w| w[0] != b'(' || w[1] != b'?' || matches!(w[2], b':' | b'=' | b'!'))
            && !source.contains("\\k")
            && !b.windows(MOST_DIGITS + 1).any(|w| w.iter().all(u8::is_ascii_digit))
    }

    fn fast(&self) -> Option<&regress::fast::Fast> {
        self.fast.get_or_init(|| regress::fast::Fast::new(self.regex()).map(Box::new)).as_deref()
    }

    /// The matcher for much text, if there is one: it is made here.
    fn dfa(&self) -> Option<&crate::dfa::Dfa> {
        self.dfa.get_or_init(|| crate::dfa::Dfa::new(&self.source, &Self::text(self.flags))).as_ref()
    }

    fn plain(regex: regress::Regex, source: &str, flags: &str) -> Self {
        Self { regex: OnceLock::from(regex), atom: None, dfa: OnceLock::from(None), fast: OnceLock::new(), slow: AtomicU8::new(0), source: source.into(), flags: Self::bits(flags), named: source.contains("(?<") }
    }

    fn bits(flags: &str) -> u16 {
        let mut bits = 0;
        for c in flags.chars() {
            bits |= match c {
                'g' => Self::GLOBAL,
                'i' => Self::IGNORE_CASE,
                'm' => Self::MULTILINE,
                'y' => Self::STICKY,
                'u' => Self::UNICODE,
                's' => Self::DOT_ALL,
                'd' => Self::INDICES,
                'v' => Self::UNICODE_SETS,
                _ => 0,
            };
        }
        bits
    }

    fn text(bits: u16) -> String {
        let mut out = String::new();
        for (c, bit) in
            [('d', Self::INDICES), ('g', Self::GLOBAL), ('i', Self::IGNORE_CASE), ('m', Self::MULTILINE), ('s', Self::DOT_ALL), ('u', Self::UNICODE), ('v', Self::UNICODE_SETS), ('y', Self::STICKY)]
        {
            if Self::on(bits, bit) {
                out.push(c);
            }
        }
        out
    }

    fn on(bits: u16, bit: u16) -> bool {
        bits & bit != 0
    }

    fn global(&self) -> bool {
        Self::on(self.flags, Self::GLOBAL)
    }

    fn sticky(&self) -> bool {
        Self::on(self.flags, Self::STICKY)
    }

    fn unicode(&self) -> bool {
        Self::on(self.flags, Self::UNICODE | Self::UNICODE_SETS)
    }

    fn indices(&self) -> bool {
        Self::on(self.flags, Self::INDICES)
    }

    fn has(&self, c: char) -> bool {
        let bit = match c {
            'd' => Self::INDICES,
            'g' => Self::GLOBAL,
            'i' => Self::IGNORE_CASE,
            'm' => Self::MULTILINE,
            's' => Self::DOT_ALL,
            'u' => Self::UNICODE,
            'v' => Self::UNICODE_SETS,
            'y' => Self::STICKY,
            _ => 0,
        };
        Self::on(self.flags, bit)
    }
}

/// The text of a replace result, built a piece at a time. A piece that would take it past [`MAX_STRING_LENGTH`] code units is refused before it is
/// copied, so the text never holds more than the longest string the replace may return.
struct Spliced(Vec<u16>);

impl Spliced {
    fn with_capacity(units: usize) -> Self {
        Self(Vec::with_capacity(units.min(MAX_STRING_LENGTH)))
    }

    /// The code units the text may still take.
    fn room(&self) -> usize {
        MAX_STRING_LENGTH - self.0.len()
    }

    fn put(&mut self, piece: Units<'_>) -> Result<(), StringTooLong> {
        if piece.len() > self.room() {
            return Err(StringTooLong);
        }
        match piece {
            Units::Ascii(b) => self.0.extend(b.iter().map(|&c| u16::from(c))),
            Units::Wide(w) => self.0.extend_from_slice(w),
        }
        Ok(())
    }

    fn put_units(&mut self, piece: &[u16]) -> Result<(), StringTooLong> {
        self.put(Units::Wide(piece))
    }
}

/// A piece of a replacement template (GetSubstitution).
#[derive(Clone)]
enum Piece {
    /// Template text written as it is.
    Text(core::ops::Range<usize>),
    /// `$&`: the matched text.
    Matched,
    /// `` $` ``: the text before the match.
    Before,
    /// `$'`: the text after the match.
    After,
    /// `$n` or `$nn`: capture n, nothing when it did not take part.
    Group(usize),
    /// `$<name>`: the named group whose name is this range of the template.
    Named(core::ops::Range<usize>),
}

/// A replacement template read into its pieces, once for all the matches that share how many captures they have and whether they have
/// named groups.
struct Template<'t> {
    text: &'t [u16],
    pieces: Vec<Piece>,
    names: usize,
}

impl<'t> Template<'t> {
    /// Reads `text` for matches with `groups` captures; `$<name>` is a piece only when the matches have named groups (`named`).
    fn read(text: &'t [u16], groups: usize, named: bool) -> Self {
        let dollar = u16::from(b'$');
        let digit = |c: u16| char::from_u32(u32::from(c)).and_then(|c| c.to_digit(10));
        let mut pieces: Vec<Piece> = Vec::new();
        let mut names = 0;
        let literal = |pieces: &mut Vec<Piece>, at: core::ops::Range<usize>| match pieces.last_mut() {
            Some(Piece::Text(r)) if r.end == at.start => r.end = at.end,
            _ => pieces.push(Piece::Text(at)),
        };
        let mut i = 0;
        while i < text.len() {
            let Some(n) = text.get(i + 1).copied().filter(|_| text[i] == dollar) else {
                literal(&mut pieces, i..i + 1);
                i += 1;
                continue;
            };
            match char::from_u32(u32::from(n)) {
                Some('$') => {
                    literal(&mut pieces, i..i + 1);
                    i += 2;
                }
                Some('&') => {
                    pieces.push(Piece::Matched);
                    i += 2;
                }
                Some('`') => {
                    pieces.push(Piece::Before);
                    i += 2;
                }
                Some('\'') => {
                    pieces.push(Piece::After);
                    i += 2;
                }
                Some('<') if named => match text[i + 2..].iter().position(|&c| c == u16::from(b'>')) {
                    Some(len) => {
                        pieces.push(Piece::Named(i + 2..i + 2 + len));
                        names += 1;
                        i += len + 3;
                    }
                    None => {
                        literal(&mut pieces, i..i + 1);
                        i += 1;
                    }
                },
                _ => {
                    let d1 = digit(n);
                    let two = d1.and_then(|d1| text.get(i + 2).copied().and_then(digit).map(|d2| (d1 * 10 + d2) as usize)).filter(|&k| k >= 1 && k <= groups);
                    let one = d1.map(|d| d as usize).filter(|&k| k >= 1 && k <= groups);
                    match (two, one) {
                        (Some(k), _) => {
                            pieces.push(Piece::Group(k));
                            i += 3;
                        }
                        (None, Some(k)) => {
                            pieces.push(Piece::Group(k));
                            i += 2;
                        }
                        _ => {
                            literal(&mut pieces, i..i + 1);
                            i += 1;
                        }
                    }
                }
            }
        }
        Self { text, pieces, names }
    }

    /// Whether the template is text alone, with nothing taken from the match.
    fn plain(&self) -> Option<&'t [u16]> {
        match self.pieces.as_slice() {
            [] => Some(&[]),
            [Piece::Text(r)] => Some(&self.text[r.clone()]),
            _ => None,
        }
    }
}

/// Text a template takes from a match: a range of the subject, or a string (what a program's `exec` gave).
#[derive(Clone, Copy)]
enum Taken<'u, 'scope> {
    Range(&'u [u16]),
    Text(JsString<'scope>),
}

impl Taken<'_, '_> {
    fn units(&self) -> Units<'_> {
        match self {
            Taken::Range(r) => Units::Wide(r),
            Taken::Text(s) => s.units(),
        }
    }
}

/// What a template is filled with for one match: the subject, where the match starts, the matched text, its captures and the values of the named
/// groups the template uses (in template order, see [`Regexps::names`]).
struct Filling<'u, 'scope> {
    units: &'u [u16],
    position: usize,
    matched: Taken<'u, 'scope>,
    captures: &'u [Option<Taken<'u, 'scope>>],
    names: &'u [Option<JsString<'scope>>],
}

impl Filling<'_, '_> {
    /// How many code units template `t` makes for this match.
    fn len(&self, t: &Template<'_>) -> usize {
        self.texts(t).fold(0usize, |n, u| n.saturating_add(u.len()))
    }

    /// The text of each piece of `t` for this match, in order (nothing for a capture or a named group that did not take part).
    fn texts<'t>(&'t self, t: &'t Template<'_>) -> impl Iterator<Item = Units<'t>> + 't {
        let units = self.units;
        let before = &units[..self.position.min(units.len())];
        let matched = self.matched.units();
        let after = &units[(self.position + matched.len()).min(units.len())..];
        let mut names = self.names.iter();
        t.pieces.iter().filter_map(move |p| match p {
            Piece::Text(r) => Some(Units::Wide(&t.text[r.clone()])),
            Piece::Matched => Some(matched),
            Piece::Before => Some(Units::Wide(before)),
            Piece::After => Some(Units::Wide(after)),
            Piece::Group(k) => self.captures.get(k - 1).and_then(Option::as_ref).map(Taken::units),
            Piece::Named(_) => names.next().and_then(Option::as_ref).map(|s| s.units()),
        })
    }
}

pub(crate) struct Regexps;

impl Regexps {
    /// The engine takes time with the square of the groups in a pattern.
    const MAX_GROUPS: usize = 10_000;

    fn compile(a: &Scope<'_, '_>, source: &str, flags: &str) -> Result<regress::Regex, Error> {
        Self::compile_units(a, source.encode_utf16(), source, flags)
    }

    fn compile_units(a: &Scope<'_, '_>, units: impl Iterator<Item = u16>, source: &str, flags: &str) -> Result<regress::Regex, Error> {
        Self::check_flags(a, flags)?;
        let engine = Self::engine_flags(flags);
        let points = Self::pattern_points(units, flags.contains('u') || flags.contains('v'));
        if points.iter().filter(|&&c| c == u32::from(b'(')).count() > Self::MAX_GROUPS {
            return Err(a.throw(ErrorKind::Syntax, "Invalid regular expression: too many groups"));
        }
        regress::Regex::from_unicode(points.into_iter(), engine.as_str()).map_err(|e| a.throw(ErrorKind::Syntax, &alloc::format!("Invalid regular expression: /{source}/{flags}: {e}")))
    }

    fn engine_flags(flags: &str) -> String {
        flags.chars().filter(|&c| ENGINE_FLAGS.contains(c)).collect()
    }

    fn pattern_points(units: impl Iterator<Item = u16>, unicode: bool) -> Vec<u32> {
        const BACKSLASH: u32 = b'\\' as u32;
        const U: u32 = b'u' as u32;
        const OPEN: u32 = b'{' as u32;
        const CLOSE: u32 = b'}' as u32;
        const LT: u32 = b'<' as u32;
        const GT: u32 = b'>' as u32;
        const PAREN: u32 = b'(' as u32;
        const QUESTION: u32 = b'?' as u32;
        const K: u32 = b'k' as u32;
        const EQ: u32 = b'=' as u32;
        const BANG: u32 = b'!' as u32;
        let points: Vec<u32> = if unicode { char::decode_utf16(units).map(|c| c.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from)).collect() } else { units.map(u32::from).collect() };
        let lead = Surrogate::lead;
        let trail = Surrogate::trail;
        let hex4 = |at: usize| -> Option<u32> {
            let digits = points.get(at..at + 4)?;
            digits.iter().try_fold(0u32, |acc, &d| Some(acc * 16 + char::from_u32(d)?.to_digit(16)?))
        };
        let mut out = Vec::with_capacity(points.len());
        let mut i = 0;
        let mut name = false;
        while i < points.len() {
            let c = points[i];
            if name && c == GT {
                name = false;
            } else if (c == PAREN && points.get(i + 1) == Some(&QUESTION) && points.get(i + 2) == Some(&LT) && !matches!(points.get(i + 3), Some(&EQ | &BANG)))
                || (c == BACKSLASH && points.get(i + 1) == Some(&K) && points.get(i + 2) == Some(&LT))
            {
                out.extend_from_slice(&points[i..i + 3]);
                i += 3;
                name = true;
                continue;
            }
            let joined = unicode || name;
            if name && lead(c) && points.get(i + 1).is_some_and(|&t| trail(t)) {
                out.push(Surrogate::join(c, points[i + 1]));
                i += 2;
                continue;
            }
            if c != BACKSLASH || i + 1 >= points.len() {
                out.push(c);
                i += 1;
                continue;
            }
            if points[i + 1] != U {
                out.extend_from_slice(&points[i..i + 2]);
                i += 2;
                continue;
            }
            if !joined && hex4(i + 2).is_none() {
                out.push(U);
                i += 2;
                continue;
            }
            if let Some(v) = hex4(i + 2) {
                if joined
                    && lead(v)
                    && points.get(i + 6) == Some(&BACKSLASH)
                    && points.get(i + 7) == Some(&U)
                    && let Some(t) = hex4(i + 8).filter(|&t| trail(t))
                {
                    out.push(Surrogate::join(v, t));
                    i += 12;
                    continue;
                }
                if lead(v) || trail(v) {
                    out.push(v);
                    i += 6;
                    continue;
                }
            } else if joined
                && points.get(i + 2) == Some(&OPEN)
                && let Some(len) = points[i + 3..].iter().position(|&d| d == CLOSE)
                && let Some(v) = points[i + 3..i + 3 + len].iter().try_fold(0u32, |acc, &d| acc.checked_mul(16)?.checked_add(char::from_u32(d)?.to_digit(16)?))
                && (lead(v) || trail(v))
            {
                out.push(v);
                i += 4 + len;
                continue;
            }
            out.extend_from_slice(&points[i..i + 2]);
            i += 2;
        }
        out
    }

    fn compiled<'scope>(a: &Scope<'scope, '_>, source: &str, flags: &str) -> Result<ScopeLocal<'scope, Static<Box<dyn core::any::Any + Send + Sync>>>, Error> {
        Self::cached(a, source, flags, false).map(|c| c.compiled)
    }

    fn compiled_string<'scope>(a: &Scope<'scope, '_>, source: JsString<'scope>, flags: &str) -> Result<ScopeLocal<'scope, Static<Box<dyn core::any::Any + Send + Sync>>>, Error> {
        if !source.lone_surrogates() {
            return Self::compiled(a, &source, flags);
        }
        let regex = Self::compile_units(a, source.encode_utf16(), source.as_str(), flags)?;
        Ok(a.mc.alloc(Static(Box::new(Compiled::plain(regex, &source, flags)) as Box<dyn core::any::Any + Send + Sync>)))
    }

    fn check_flags(a: &Scope<'_, '_>, flags: &str) -> Result<(), Error> {
        let bad = flags.chars().enumerate().any(|(i, c)| !FLAGS.contains(c) || flags[..i].contains(c)) || (flags.contains('u') && flags.contains('v'));
        if bad {
            return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Invalid flags supplied to RegExp constructor '{flags}'")));
        }
        Ok(())
    }

    /// `literal`: the parser has found the pattern to be valid.
    fn cached<'scope>(a: &Scope<'scope, '_>, source: &str, flags: &str, literal: bool) -> Result<j8framework::RegExpCompiled<'scope>, Error> {
        let slot = &a.context.get().regexp_cache[j8framework::RegExpCompiled::bucket(source, flags)];
        if let Some(c) = slot.get().filter(|c| **c.source == *source && **c.flags == *flags) {
            return Ok((*c).clone());
        }
        let waits = literal && !cfg!(debug_assertions) && Compiled::plain_syntax(source, flags);
        let regex = if waits { None } else { Some(Self::compile(a, source, flags)?) };
        let regex = Compiled::new(regex, source, flags);
        let compiled = a.mc.alloc(Static(Box::new(regex) as Box<dyn core::any::Any + Send + Sync>));
        let entry = j8framework::RegExpCompiled { source: a.string(source), flags: a.string(flags), compiled };
        slot.set(a.mc.gc_scope(), Some(a.mc.alloc(entry.clone())));
        Ok(entry)
    }

    fn make<'scope>(a: &Scope<'scope, '_>, c: &j8framework::RegExpCompiled<'scope>) -> JsObject<'scope> {
        let kind = ObjectKind::RegExp(RegExpData { source: c.source, flags: c.flags, compiled: c.compiled, legacy: true });
        let o = ObjectData { kind, proto: Some(a.context.regexp_proto), ..ObjectData::default() }.alloc(a.mc);
        Self::stamp(a, o, 0.0.into());
        o
    }

    fn stamp<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, v: Value<'scope>) {
        if let Some(p) = a.context.regexp_pristine.get().as_ref() {
            o.fill(a.mc, p.last_index, core::iter::once(Slot::Data(v)));
            return;
        }
        o.define(a.mc, "lastIndex", Property { slot: Slot::Data(v), enumerable: false, writable: true, configurable: false });
    }

    fn literal_bucket(ptr: usize, len: usize, flags: u16) -> usize {
        let mixed = (ptr as u64 ^ (len as u64).rotate_left(32) ^ u64::from(flags).rotate_left(48)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        usize::try_from(mixed >> 40).unwrap_or(0) % j8framework::RegExpCompiled::BUCKETS
    }

    fn literal_load<'scope>(
        slot: &j8framework::GcSlot<'scope, j8framework::RegExpLiteralEntry<'scope>>,
        ptr: usize,
        len: usize,
        flags: u16,
        source: &str,
    ) -> Option<j8framework::RegExpShared<'scope>> {
        let e = slot.get()?;
        (e.ptr == ptr && e.len == len && e.flags == flags && **e.compiled.source == *source).then_some(e.shared)
    }

    fn fresh<'scope>(a: &Scope<'scope, '_>, shared: j8framework::RegExpShared<'scope>) -> JsObject<'scope> {
        let o = j8framework::Object::regexp_with(a.mc, a.context.regexp_proto, shared);
        Self::stamp(a, o, 0.0.into());
        o
    }

    fn literal_store<'scope>(a: &Scope<'scope, '_>, bucket: usize, entry: j8framework::RegExpLiteralEntry<'scope>) {
        let cache = &a.context.get().regexp_literals;
        let buddy = (bucket + 1) % j8framework::RegExpCompiled::BUCKETS;
        let key = |e: &j8framework::RegExpLiteralEntry<'scope>| e.ptr == entry.ptr && e.len == entry.len && e.flags == entry.flags;
        let at = if cache[bucket].get().is_none_or(|e| key(&e)) || cache[buddy].get().is_some_and(|e| !key(&e)) { bucket } else { buddy };
        cache[at].set(a.mc.gc_scope(), Some(a.mc.alloc(entry)));
    }

    pub(crate) fn literal<'scope>(a: &Scope<'scope, '_>, source: &str, flags: u16) -> Result<Value<'scope>, Error> {
        let ptr = source.as_ptr().addr();
        let len = source.len();
        let bucket = Self::literal_bucket(ptr, len, flags);
        let buddy = (bucket + 1) % j8framework::RegExpCompiled::BUCKETS;
        let hit = {
            let cache = &a.context.get().regexp_literals;
            Self::literal_load(&cache[bucket], ptr, len, flags, source).or_else(|| Self::literal_load(&cache[buddy], ptr, len, flags, source))
        };
        if let Some(shared) = hit {
            return Ok(Self::fresh(a, shared).into());
        }
        let compiled = Self::cached(a, source, &Compiled::text(flags), true)?;
        let shared = j8framework::Object::share_regexp(a.mc, RegExpData { source: compiled.source, flags: compiled.flags, compiled: compiled.compiled, legacy: true });
        Self::literal_store(a, bucket, j8framework::RegExpLiteralEntry { ptr, len, flags, compiled, shared });
        Ok(Self::fresh(a, shared).into())
    }

    pub(crate) fn is_regexp<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<bool, Error> {
        if v.as_object().is_none() {
            return Ok(false);
        }
        let m = a.get_symbol(v, a.context.symbols.match_, v)?;
        if m != Value::Undefined {
            return Ok(a.to_boolean(m));
        }
        Ok(Self::regexp(v).is_some())
    }

    /// Whether it is the constructor of the running realm.
    fn is_regexp_ctor<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>) -> bool {
        matches!(v.kind(), ValueKind::Object(f) if ScopeLocal::ptr_eq(f, a.context.regexp_ctor))
    }

    fn initialize<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, pattern: Value<'scope>, flags: Value<'scope>) -> Result<(), Error> {
        let source = if pattern == Value::Undefined { a.string("") } else { a.to_string(pattern)? };
        let flags = if flags == Value::Undefined { a.string("") } else { a.to_string(flags)? };
        let compiled = Self::compiled_string(a, source, &flags)?;
        let legacy = matches!(&o.borrow().kind, ObjectKind::RegExp(d) if d.legacy);
        o.borrow_mut(a.mc).kind = ObjectKind::RegExp(RegExpData { source, flags, compiled, legacy });
        a.set_named(o.into(), "lastIndex", 0.0.into())
    }

    fn alloc<'scope>(a: &mut Scope<'scope, '_>, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = a.proto_from_ctor(new_target, a.context.regexp_proto)?;
        let legacy = new_target == Value::Undefined || Self::is_regexp_ctor(a, new_target);
        let empty = a.string("");
        let compiled = Self::compiled(a, "", "")?;
        let kind = ObjectKind::RegExp(RegExpData { source: empty, flags: empty, compiled, legacy });
        let o = ObjectData { kind, proto: Some(proto), ..ObjectData::default() }.alloc(a.mc);
        if ScopeLocal::ptr_eq(proto, a.context.regexp_proto) {
            Self::stamp(a, o, Value::Undefined);
        } else {
            o.define(a.mc, "lastIndex", Property { slot: Slot::Data(Value::Undefined), enumerable: false, writable: true, configurable: false });
        }
        Ok(o)
    }

    fn create<'scope>(a: &mut Scope<'scope, '_>, pattern: Value<'scope>, flags: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let o = Self::alloc(a, Value::Undefined)?;
        Self::initialize(a, o, pattern, flags)?;
        Ok(o)
    }

    fn construct<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        let (pattern, flags) = (args.at(0), args.at(1));
        if new_target == Value::Undefined
            && let (ValueKind::String(source), ValueKind::String(flags)) = (pattern.kind(), flags.kind())
        {
            let compiled = Self::compiled_string(a, source, &flags)?;
            return Ok(Self::make(a, &j8framework::RegExpCompiled { source, flags, compiled }).into());
        }
        let pattern_is_regexp = Self::is_regexp(a, pattern)?;
        let mut new_target = new_target;
        if new_target == Value::Undefined {
            if pattern_is_regexp && flags == Value::Undefined {
                let ctor = a.get_named(pattern, "constructor")?;
                if Self::is_regexp_ctor(a, ctor) {
                    return Ok(pattern);
                }
            }
            new_target = Value::Undefined;
        }
        let (p, f) = if let Some(o) = Self::regexp(pattern) {
            let (source, original, _) = Self::data(o);
            (source.into(), if flags == Value::Undefined { original.into() } else { flags })
        } else if pattern_is_regexp {
            let source = a.get_named(pattern, "source")?;
            let f = if flags == Value::Undefined { a.get_named(pattern, "flags")? } else { flags };
            (source, f)
        } else {
            (pattern, flags)
        };
        let o = Self::alloc(a, new_target)?;
        Self::initialize(a, o, p, f)?;
        Ok(o.into())
    }

    fn compile_method<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this(a, this)?;
        if !matches!(&o.borrow().kind, ObjectKind::RegExp(d) if d.legacy) || a.is_elsewhere(o) {
            return Err(a.throw(ErrorKind::Type, "RegExp.prototype.compile cannot be used on RegExp subclass instances"));
        }
        let (p, f) = match Self::regexp(args.at(0)) {
            Some(src) => {
                if args.at(1) != Value::Undefined {
                    return Err(a.throw(ErrorKind::Type, "Cannot supply flags when constructing one RegExp from another"));
                }
                let (s, fl, _) = Self::data(src);
                (s.into(), fl.into())
            }
            None => (args.at(0), args.at(1)),
        };
        Self::initialize(a, o, p, f)?;
        Ok(o.into())
    }

    fn regexp(v: Value<'_>) -> Option<JsObject<'_>> {
        match v.kind() {
            ValueKind::Object(o) if matches!(o.borrow().kind, ObjectKind::RegExp(_)) => Some(o),
            _ => None,
        }
    }

    fn this<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        Self::regexp(this).ok_or_else(|| a.throw(ErrorKind::Type, "RegExp.prototype method called on an incompatible receiver"))
    }

    fn this_object<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<Value<'scope>, Error> {
        match this.kind() {
            ValueKind::Object(_) => Ok(this),
            _ => Err(a.throw(ErrorKind::Type, "RegExp.prototype method called on a non-object")),
        }
    }

    fn data(o: JsObject<'_>) -> (JsString<'_>, JsString<'_>, ScopeLocal<'_, Static<Box<dyn core::any::Any + Send + Sync>>>) {
        let d = o.regexp().expect("checked to be a regexp");
        (d.source, d.flags, d.compiled)
    }

    fn with_program<R>(o: JsObject<'_>, f: impl FnOnce(&Compiled) -> R) -> R {
        let compiled = o.regexp().expect("checked to be a regexp").compiled;
        f(compiled.0.downcast_ref::<Compiled>().expect("a compiled regex"))
    }

    /// Remembers that `o` was found in `s`, for `RegExp.$1`: by a search from `from`, or by taking every match from there on.
    #[inline]
    fn keep<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, s: JsString<'scope>, from: usize, every: bool) {
        a.context.get().last_match.keep(a.mc, o.regexp().expect("checked to be a regexp").compiled, s, from, every);
    }

    /// The text searched last and the match in it, found again.
    fn last_match<'scope>(a: &Scope<'scope, '_>) -> Result<Option<(JsString<'scope>, Found)>, Error> {
        let last = &a.context.get().last_match;
        let (Some(program), Some(s)) = (last.program.get(), last.text.get()) else { return Ok(None) };
        let c = program.0.downcast_ref::<Compiled>().expect("a compiled regex");
        let kept = last.from.load(Relaxed);
        let mut from = usize::try_from(kept >> 2).unwrap_or(usize::MAX);
        let units = s.units();
        let mut found = None;
        while from <= units.len() {
            let Some(m) = Self::find_in(c, &s, units, from, c.sticky(), a.stop)? else { break };
            from = if m.range.is_empty() { Self::hop(units, m.range.end, c.unicode()) } else { m.range.end };
            found = Some(m);
            if kept & LastMatch::EVERY == 0 {
                break;
            }
        }
        Ok(found.map(|m| (s, m)))
    }

    /// The properties about the last match belong to `RegExp` itself, not to what inherits from it.
    fn only_regexp<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<(), Error> {
        match this.as_object() {
            Some(o) if ScopeLocal::ptr_eq(o, a.context.regexp_ctor) => Ok(()),
            _ => Err(a.throw(ErrorKind::Type, "RegExp's static properties can only be read from RegExp itself")),
        }
    }

    /// `RegExp.$1` to `RegExp.$9`, for `N` from 1 to 9, and `RegExp.lastMatch` for 0.
    fn last_group<'scope, const N: usize>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        Self::last_part(a, |m, _| if N == 0 { Some(m.range.clone()) } else { m.groups.get(N - 1).cloned().flatten() })
    }

    fn last_paren<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        Self::last_part(a, |m, _| m.groups.last().cloned().flatten())
    }

    fn left_context<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        Self::last_part(a, |m, _| Some(0..m.range.start))
    }

    fn right_context<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        Self::last_part(a, |m, len| Some(m.range.end..len))
    }

    fn last_part<'scope>(a: &Scope<'scope, '_>, part: impl FnOnce(&Found, usize) -> Option<core::ops::Range<usize>>) -> Result<Value<'scope>, Error> {
        let Some((s, m)) = Self::last_match(a)? else { return Ok(a.string("").into()) };
        let units = s.units();
        Ok(part(&m, units.len()).map_or_else(|| a.string("").into(), |r| Self::cut(a, s, units, r.start, r.end)))
    }

    fn last_input<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        let last = &a.context.get().last_match;
        let text = if last.from.load(Relaxed) & LastMatch::REPLACED == 0 { last.text.get() } else { last.input.get() };
        Ok(text.unwrap_or_else(|| a.string("")).into())
    }

    fn set_last_input<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::only_regexp(a, this)?;
        let text = a.to_string(args.at(0))?;
        let last = &a.context.get().last_match;
        last.input.set(a.mc.gc_scope(), Some(text));
        last.from.fetch_or(LastMatch::REPLACED, Relaxed);
        Ok(Value::Undefined)
    }

    /// Every search starts here: a search asked to stop because the isolate is terminating does not start,
    /// so a loop of searches (a global replace, split or match) stops between two of them.
    fn awake(stop: &Termination) -> Result<(), Error> {
        if stop.observe() { Err(Error::Terminated) } else { Ok(()) }
    }

    fn halted(halt: regress::Halt) -> Error {
        match halt {
            regress::Halt::Stopped => Error::Terminated,
            regress::Halt::TooLong => Error::Range(String::from("The regular expression takes too much memory")),
        }
    }

    /// `at`, or the unit before if `at` is in the middle of a pair.
    fn whole(at: usize, unit: impl Fn(usize) -> Option<u16>) -> usize {
        let splits = at > 0 && unit(at).is_some_and(|u| Surrogate::trail(u.into())) && unit(at - 1).is_some_and(|u| Surrogate::lead(u.into()));
        at - usize::from(splits)
    }

    fn first_match(c: &Compiled, units: &[u16], start: usize, stop: &Termination) -> Result<Option<regress::Match>, Error> {
        if !c.unicode() {
            Self::awake(stop)?;
            return c.regex().first_from_ucs2(units, start, &|| stop.observe()).map_err(Self::halted);
        }
        // A search that begins in the middle of a pair begins with the pair.
        let mut from = Self::whole(start, |i| units.get(i).copied());
        // How often it is asked whether to stop before the search goes on with notes of what it tried.
        let left = core::cell::Cell::new(16 + units.len().saturating_sub(from) / 512);
        loop {
            Self::awake(stop)?;
            let much = || {
                left.set(left.get().saturating_sub(1));
                left.get() == 0 && c.fast().is_some()
            };
            let found = c.regex().first_from_utf16(units, from, &|| stop.observe() || much());
            if found.is_err() && left.get() == 0 {
                Self::awake(stop)?;
                if let Some(found) = Self::in_points(c, units, from, stop)? {
                    return Ok(found);
                }
            }
            let Some(m) = found.map_err(Self::halted)? else { return Ok(None) };
            let end = m.range().end;
            let splits = end > 0 && units.get(end - 1).is_some_and(|&u| Surrogate::lead(u.into())) && units.get(end).is_some_and(|&u| Surrogate::trail(u.into()));
            if !splits {
                return Ok(Some(m));
            }
            from = m.range().start + 1;
            if units.get(from - 1).is_some_and(|&u| Surrogate::lead(u.into())) && units.get(from).is_some_and(|&u| Surrogate::trail(u.into())) {
                from += 1;
            }
        }
    }

    /// As [`Self::first_match`] for a pattern that takes pairs as one, with the program for single units: slower to begin, but no way is tried twice.
    fn in_points(c: &Compiled, units: &[u16], from: usize, stop: &Termination) -> Result<Option<Option<regress::Match>>, Error> {
        let (mut points, mut places) = (Vec::with_capacity(units.len()), Vec::with_capacity(units.len() + 1));
        let mut at = 0;
        for point in char::decode_utf16(units.iter().copied()) {
            places.push(at);
            at += point.as_ref().map_or(1, |c| c.len_utf16());
            points.push(point.map_or_else(|e| e.unpaired_surrogate().into(), u32::from));
        }
        places.push(at);
        let start = places.partition_point(|&at| at < from);
        let there = |r: core::ops::Range<usize>| places[r.start]..places[r.end];
        let found = Self::quickly::<true, _, _>(c, &points, start, false, None, stop, |r, room| (there(r), room.groups().map(|g| g.map(there)).collect()))?;
        Ok(found.map(|found| found.map(|(range, groups)| c.regex().matched(range, groups))))
    }

    /// Searches with the program for single units: `take` gets the match and its groups. None if there is no such program, or the search took more
    /// than `steps`.
    fn quickly<const CAPTURES: bool, U: regress::fast::Unit, R>(
        c: &Compiled, units: &[U], start: usize, here: bool, steps: Option<u32>, stop: &Termination, take: impl FnOnce(core::ops::Range<usize>, &regress::fast::Room) -> R,
    ) -> Result<Option<Option<R>>, Error> {
        thread_local!(static ROOM: core::cell::Cell<Option<Box<regress::fast::Room>>> = const { core::cell::Cell::new(None) });
        let Some(fast) = c.fast() else { return Ok(None) };
        let mut room = ROOM.take().unwrap_or_default();
        let watch = || stop.observe();
        let found = if CAPTURES { fast.find(units, start, here, &mut room, steps, &watch) } else { fast.find_span(units, start, here, &mut room, steps, &watch) };
        let found = match found {
            Ok(found) => Ok(Some(found.map(|r| take(r, &room)))),
            Err(regress::fast::Left::Steps) => Ok(None),
            Err(regress::fast::Left::Halt(halt)) => Err(Self::halted(halt)),
        };
        room.shrink();
        ROOM.set(Some(room));
        found
    }

    fn found(c: &Compiled, range: core::ops::Range<usize>, groups: Vec<Option<core::ops::Range<usize>>>) -> Found {
        if !c.named {
            return Found { range, groups, named: Vec::new() };
        }
        let m = c.regex().matched(range, groups);
        let named = m.named_groups().map(|(n, r)| (String::from(n), r)).collect();
        Found { range: m.range(), groups: m.captures, named }
    }

    /// The first match in 16-bit units from `start` on, or if `here` the one there.
    fn find(c: &Compiled, units: &[u16], start: usize, here: bool, stop: &Termination) -> Result<Option<Found>, Error> {
        if !c.unicode() {
            Self::awake(stop)?;
            if let Some(found) = Self::quickly::<true, _, _>(c, units, start, here, None, stop, |r, room| (r, room.groups().collect()))? {
                return Ok(found.map(|(range, groups)| Self::found(c, range, groups)));
            }
        }
        let found = Self::first_match(c, units, start, stop)?.filter(|m| !here || m.range.start == start);
        Ok(found.map(|m| Self::found(c, m.range, m.captures)))
    }

    /// As [`Self::find`] in ASCII, for whom `take` and `other` tell the rest of a match from.
    fn seek_ascii<const CAPTURES: bool, R>(
        c: &Compiled, s: &str, start: usize, here: bool, stop: &Termination, take: impl Fn(core::ops::Range<usize>, &regress::fast::Room) -> R,
        other: impl Fn(core::ops::Range<usize>, Vec<Option<core::ops::Range<usize>>>) -> R, dfa: impl Fn(&crate::dfa::Dfa) -> Option<(core::ops::Range<usize>, R)>,
    ) -> Result<Option<R>, Error> {
        if c.regex().asks_past_ascii() {
            Self::awake(stop)?;
            return Ok(None);
        }
        let units = s.as_bytes();
        let kept = |d| dfa(d).filter(|(r, _)| !here || r.start == start).map(|(_, found)| found);
        let much = || c.slow.load(Relaxed) >= Compiled::OFTEN && s.len().saturating_sub(start) >= Compiled::MUCH_TEXT;
        match c.dfa.get() {
            Some(None) => {}
            Some(Some(d)) if much() => return Ok(kept(d)),
            _ => {
                if let Some(found) = Self::quickly::<CAPTURES, _, _>(c, units, start, here, Some(Compiled::STEPS), stop, &take)? {
                    return Ok(found);
                }
                if let Some(d) = c.dfa() {
                    let times = c.slow.load(Relaxed);
                    c.slow.store(times.saturating_add(1), Relaxed);
                    return Ok(kept(d));
                }
            }
        }
        if let Some(found) = Self::quickly::<CAPTURES, _, _>(c, units, start, here, None, stop, &take)? {
            return Ok(found);
        }
        let found = c.regex().first_from(s, start, &|| stop.observe()).map_err(Self::halted)?.filter(|m| !here || m.range.start == start);
        Ok(found.map(|m| other(m.range, m.captures)))
    }

    /// Where the text that the whole pattern is, is.
    fn atom_at(atom: &str, s: &str, start: usize, here: bool) -> Option<core::ops::Range<usize>> {
        let at = if here { s.get(start..)?.starts_with(atom).then_some(start) } else { Self::seek(s, atom, start) }?;
        Some(at..at + atom.len())
    }

    fn find_ascii(c: &Compiled, s: &str, start: usize, here: bool, stop: &Termination) -> Result<Option<Found>, Error> {
        Self::awake(stop)?;
        if let Some(atom) = &c.atom {
            return Ok(Self::atom_at(atom, s, start, here).map(|range| Found { range, groups: Vec::new(), named: Vec::new() }));
        }
        let take = |r, room: &regress::fast::Room| Self::found(c, r, room.groups().collect());
        Self::seek_ascii::<true, _>(c, s, start, here, stop, take, |r, groups| Self::found(c, r, groups), |d| d.find(s, start).map(|(r, groups)| (r.clone(), Self::found(c, r, groups))))
    }

    fn span(c: &Compiled, s: &str, start: usize, here: bool, stop: &Termination) -> Result<Option<core::ops::Range<usize>>, Error> {
        if start > s.len() {
            return Ok(None);
        }
        Self::awake(stop)?;
        if let Some(atom) = &c.atom {
            return Ok(Self::atom_at(atom, s, start, here));
        }
        Self::seek_ascii::<false, _>(c, s, start, here, stop, |r, _| r, |r, _| r, |d| d.find_at(s, start).map(|r| (r.clone(), r)))
    }

    fn text<'scope>(a: &Scope<'scope, '_>, units: &[u16], r: Option<core::ops::Range<usize>>) -> Value<'scope> {
        r.map_or(Value::Undefined, |r| a.string_units(&units[r]).into())
    }

    fn index<'scope>(i: usize) -> Value<'scope> {
        Value::Number(f64::from(u32::try_from(i).unwrap_or(u32::MAX)))
    }

    fn pair<'scope>(a: &Scope<'scope, '_>, r: Option<&core::ops::Range<usize>>) -> Value<'scope> {
        r.map_or(Value::Undefined, |r| a.array(alloc::vec![Self::index(r.start), Self::index(r.end)]).into())
    }

    fn builtin_exec<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, s: JsString<'scope>) -> Result<Value<'scope>, Error> {
        let li = a.get_named(o.into(), "lastIndex")?;
        let last = a.to_length(li)?;
        Self::exec_from(a, o, last, s, false)
    }

    /// How many texts of a match, itself and its groups, need no vector on their way to the array.
    const FEW: usize = 8;

    fn exec_from<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>, direct: bool) -> Result<Value<'scope>, Error> {
        let (global, sticky, indices) = Self::with_program(o, |c| (c.global(), c.sticky(), c.indices()));
        let ascii = s.unit_ascii();
        let units = if ascii { Cow::Borrowed(&[][..]) } else { s.units().to_wide() };
        let text = |a: &Scope<'scope, '_>, r: Option<core::ops::Range<usize>>| if ascii { r.map_or(Value::Undefined, |r| a.piece(s, &s[r]).into()) } else { Self::text(a, &units, r) };
        #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
        let len = (if ascii { s.len() } else { units.len() }) as f64;
        let last = if global || sticky { last } else { 0.0 };
        if last > len {
            if global || sticky {
                Self::write_last(a, o, direct, 0)?;
            }
            return Ok(Value::Null);
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked not to exceed the length")]
        let start = last as usize;
        let start = if !ascii && Self::with_program(o, Compiled::unicode) { Self::whole(start, |i| units.get(i).copied()) } else { start };
        let stop = a.stop;
        let found = Self::with_program(o, |c| if ascii { Self::find_ascii(c, &s, start, sticky, stop) } else { Self::find(c, &units, start, sticky, stop) })?;
        let Some(m) = found else {
            if global || sticky {
                Self::write_last(a, o, direct, 0)?;
            }
            return Ok(Value::Null);
        };
        if global || sticky {
            Self::write_last(a, o, direct, m.range.end)?;
        }
        Self::keep(a, o, s, start, false);
        let texts = core::iter::once(Some(m.range.clone())).chain(m.groups.iter().cloned()).map(|r| text(a, r));
        let mut few = [Value::Undefined; Self::FEW];
        let arr = if let Some(few) = few.get_mut(..1 + m.groups.len()) {
            few.iter_mut().zip(texts).for_each(|(to, text)| *to = text);
            a.array_from_slice(few)
        } else {
            a.array(texts.collect())
        };
        let groups = if m.named.is_empty() { None } else { Some(ObjectData::default().alloc(a.mc)) };
        let own = [("index", Self::index(m.range.start)), ("input", s.into()), ("groups", groups.map_or(Value::Undefined, Value::Object))];
        if let Some(p) = a.context.regexp_pristine.get().as_ref() {
            arr.fill(a.mc, p.found, own.map(|(_, v)| j8framework::Slot::Data(v)));
        } else {
            for (name, v) in own {
                a.create_data_property_or_throw(arr, Key::Str(name), v)?;
            }
        }
        if let Some(g) = groups {
            for (n, r) in &m.named {
                let v = text(a, r.clone());
                a.create_data_property_or_throw(g, Key::Str(n), v)?;
            }
        }
        if indices {
            let mut pairs = alloc::vec![Self::pair(a, Some(&m.range))];
            pairs.extend(m.groups.iter().map(|g| Self::pair(a, g.as_ref())));
            let ind = a.array(pairs);
            let ig = if m.named.is_empty() { Value::Undefined } else { ObjectData::default().alloc(a.mc).into() };
            if let Some(igo) = ig.as_object() {
                for (n, r) in &m.named {
                    let v = Self::pair(a, r.as_ref());
                    a.create_data_property_or_throw(igo, Key::Str(n), v)?;
                }
            }
            a.create_data_property_or_throw(ind, Key::Str("groups"), ig)?;
            a.create_data_property_or_throw(arr, Key::Str("indices"), ind.into())?;
        }
        Ok(arr.into())
    }

    fn open<'scope>(a: &Scope<'scope, '_>, r: Value<'scope>, wide: bool) -> Option<(JsObject<'scope>, f64)> {
        let o = r.as_object()?;
        if o.regexp().is_none() || o.has_symbols() {
            return None;
        }
        let proto = o.proto()?;
        if !ScopeLocal::ptr_eq(proto, a.context.regexp_proto) {
            return None;
        }
        let saved = a.context.regexp_pristine.get().as_ref()?;
        if o.props().shape() != Some(saved.last_index) {
            return None;
        }
        let Slot::Data(v) = o.props().slot(0) else { return None };
        let last = v.as_number()?;
        let props = proto.props();
        if props.shape() != Some(saved.shape) {
            return None;
        }
        let words = if wide { &saved.words[..] } else { &saved.words[..1] };
        props.same_words(words).then_some((o, last))
    }

    fn symbol_holds(a: &Scope<'_, '_>, index: usize) -> bool {
        let Some(saved) = a.context.regexp_pristine.get().as_ref() else { return false };
        let Some(&expected) = saved.methods.get(index) else { return false };
        let symbols = &a.context.symbols;
        let sym = match index {
            SYM_MATCH => symbols.match_,
            SYM_MATCH_ALL => symbols.match_all,
            SYM_REPLACE => symbols.replace,
            SYM_SEARCH => symbols.search,
            SYM_SPLIT => symbols.split,
            _ => return false,
        };
        a.context.regexp_proto.borrow().get_own_symbol(sym).is_some_and(|prop| matches!(prop.slot, Slot::Data(v) if v.as_object().is_some_and(|f| ScopeLocal::ptr_eq(f, expected))))
    }

    fn species_builtin(a: &Scope<'_, '_>) -> bool {
        let Some(saved) = a.context.regexp_pristine.get().as_ref() else { return false };
        let props = a.context.regexp_proto.get().props();
        if !props.same_words(&[saved.constructor]) {
            return false;
        }
        let Some(ctor) = saved.constructor.1.as_object() else { return false };
        ctor.borrow().get_own_symbol(a.context.symbols.species).is_some_and(|prop| matches!(prop.slot, Slot::Accessor { get: Some(g), set: None } if ScopeLocal::ptr_eq(g, saved.species)))
    }

    fn prepared<'scope>(a: &mut Scope<'scope, '_>, recv: Value<'scope>, arg: Value<'scope>, wide: bool, sym: usize) -> Result<Option<(JsObject<'scope>, f64, JsString<'scope>)>, Error> {
        if matches!(recv.kind(), ValueKind::Object(_)) || arg.as_object().is_none() {
            return Ok(None);
        }
        let Some((rx, last)) = Self::open(a, arg, wide) else { return Ok(None) };
        if !Self::symbol_holds(a, sym) {
            return Ok(None);
        }
        let s = match recv.kind() {
            ValueKind::String(s) => s,
            _ => a.to_string(recv)?,
        };
        Ok(Some((rx, last, s)))
    }

    fn write_last<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, direct: bool, at: usize) -> Result<(), Error> {
        if direct {
            Self::set_last(a, o, at);
            Ok(())
        } else {
            a.set_named(o.into(), "lastIndex", Self::index(at))
        }
    }

    fn hop(units: Units<'_>, index: usize, unicode: bool) -> usize {
        if unicode
            && let (Some(lead), Some(trail)) = (units.get(index), units.get(index + 1))
            && (0xd800..0xdc00).contains(&lead)
            && (0xdc00..0xe000).contains(&trail)
        {
            return index + 2;
        }
        index + 1
    }

    fn place(units: Units<'_>, q: usize, start: usize, unicode: bool) -> (bool, usize) {
        if start <= q || !unicode || matches!(units, Units::Ascii(_)) {
            return (true, start);
        }
        let mut at = q;
        while at < start {
            at = Self::hop(units, at, true);
        }
        if at == start { (true, start) } else { (false, at) }
    }

    fn cut<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, units: Units<'_>, from: usize, to: usize) -> Value<'scope> {
        match units {
            Units::Ascii(bytes) => {
                if to == from.wrapping_add(1)
                    && let Some(&cached) = bytes.get(from).and_then(|&b| a.context.chars.get(usize::from(b)))
                {
                    return cached.into();
                }
                let text: &str = &s;
                a.piece(s, &text[from..to]).into()
            }
            Units::Wide(wide) => Self::text(a, wide, Some(from..to)),
        }
    }

    fn grouped(c: &Compiled) -> bool {
        c.atom.is_none() && (c.unicode() || c.captures())
    }

    fn room(len: usize, lim: f64) -> bool {
        #[expect(clippy::cast_precision_loss, reason = "a result length is far below 2^53")]
        let n = len as f64;
        n < lim
    }

    fn fast_match<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>) -> Result<Value<'scope>, Error> {
        let units = s.units();
        let mut items = Charged::new();
        let stop = a.stop;
        let global = Self::with_program(o, |c| {
            if !c.global() {
                return Ok(false);
            }
            if !c.sticky()
                && let (Some(atom), Units::Ascii(_)) = (c.atom.as_deref(), units)
                && let [b] = atom.as_bytes()
            {
                let cached = a.context.chars.get(usize::from(*b)).copied();
                let text: &str = &s;
                let mut start = 0usize;
                while let Some(rel) = text[start..].find(char::from(*b)) {
                    let i = start + rel;
                    items.push(a, cached.map_or_else(|| Self::cut(a, s, units, i, i + 1), Value::from), 0).map_err(|Refused| Refused::array(a))?;
                    start = i + 1;
                }
                return Ok(true);
            }
            let (unicode, sticky, n) = (c.unicode(), c.sticky(), units.len());
            let mut start = 0usize;
            while start <= n {
                let Some(range) = Self::locate(c, &s, units, start, sticky, stop)? else { break };
                let next = if range.is_empty() { Self::hop(units, range.end, unicode) } else { range.end };
                items.push(a, Self::cut(a, s, units, range.start, range.end), 0).map_err(|Refused| Refused::array(a))?;
                start = next;
            }
            Ok(true)
        })?;
        if !global {
            return Self::exec_from(a, o, Self::length_from_number(last), s, true);
        }
        Self::set_last(a, o, 0);
        if items.is_empty() {
            return Ok(Value::Null);
        }
        Self::keep(a, o, s, 0, true);
        let (items, _charge) = items.into_parts();
        Ok(a.array(items).into())
    }

    fn fast_search<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, s: JsString<'scope>) -> Result<Value<'scope>, Error> {
        let units = s.units();
        Ok(match Self::with_program(o, |c| Ok::<_, Error>(Self::locate(c, &s, units, 0, c.sticky(), a.stop)?.map(|r| r.start)))? {
            Some(i) => {
                Self::keep(a, o, s, 0, false);
                Self::index(i)
            }
            None => (-1.0).into(),
        })
    }

    fn split_limit<'scope>(a: &mut Scope<'scope, '_>, limit: Value<'scope>) -> Result<Option<f64>, Error> {
        if limit == Value::Undefined {
            return Ok(Some(MAX_SPLIT));
        }
        if limit.as_object().is_some() {
            return Ok(None);
        }
        Ok(Some(f64::from(a.to_uint32(limit)?)))
    }

    fn fast_split<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, s: JsString<'scope>, lim: f64) -> Result<Value<'scope>, Error> {
        if lim == 0.0 {
            return Ok(a.array(Vec::new()).into());
        }
        let units = s.units();
        let mut items = Charged::new();
        if units.is_empty() {
            let matched = Self::with_program(o, |c| Ok::<_, Error>(Self::locate(c, &s, units, 0, true, a.stop)?.is_some()))?;
            if !matched {
                items.push(a, s.into(), 0).map_err(|Refused| Refused::array(a))?;
            }
            let (items, _charge) = items.into_parts();
            return Ok(a.array(items).into());
        }
        Self::with_program(o, |c| Self::split_scan(a, c, s, units, lim, &mut items))?;
        if items.len() > 1 {
            Self::keep(a, o, s, 0, true);
        }
        let (items, _charge) = items.into_parts();
        Ok(a.array(items).into())
    }

    fn split_scan<'scope>(a: &Scope<'scope, '_>, c: &Compiled, s: JsString<'scope>, units: Units<'_>, lim: f64, items: &mut Charged<Value<'scope>>) -> Result<(), Error> {
        if let (Some(atom), Units::Ascii(_)) = (c.atom.as_deref(), units)
            && atom.is_ascii()
        {
            let step = atom.len();
            let text: &str = &s;
            let n = text.len();
            let mut p = 0usize;
            while p < n && Self::room(items.len(), lim) {
                let Some(rel) = text[p..].find(atom) else { break };
                let q = p + rel;
                items.push(a, Self::cut(a, s, units, p, q), 0).map_err(|Refused| Refused::array(a))?;
                if !Self::room(items.len(), lim) {
                    return Ok(());
                }
                p = q + step;
            }
            if Self::room(items.len(), lim) {
                items.push(a, Self::cut(a, s, units, p, n), 0).map_err(|Refused| Refused::array(a))?;
            }
            return Ok(());
        }
        let (n, unicode) = (units.len(), c.unicode());
        let mut p = 0usize;
        let mut q = 0usize;
        if Self::grouped(c) {
            while q < n && Self::room(items.len(), lim) {
                let Some(m) = Self::find_in(c, &s, units, q, false, a.stop)? else { break };
                if m.range.start < q || m.range.start >= n {
                    break;
                }
                let (ok, at) = Self::place(units, q, m.range.start, unicode);
                if !ok {
                    q = at;
                    continue;
                }
                q = at;
                let end = m.range.end.min(n);
                if end == p {
                    q = Self::hop(units, q, unicode);
                    continue;
                }
                items.push(a, Self::cut(a, s, units, p, q), 0).map_err(|Refused| Refused::array(a))?;
                if !Self::room(items.len(), lim) {
                    return Ok(());
                }
                for g in &m.groups {
                    let piece = match g {
                        Some(r) => Self::cut(a, s, units, r.start, r.end.min(n)),
                        None => Value::Undefined,
                    };
                    items.push(a, piece, 0).map_err(|Refused| Refused::array(a))?;
                    if !Self::room(items.len(), lim) {
                        return Ok(());
                    }
                }
                p = end;
                q = end;
            }
        } else {
            while q < n && Self::room(items.len(), lim) {
                let Some(range) = Self::locate(c, &s, units, q, false, a.stop)? else { break };
                if range.start < q || range.start >= n {
                    break;
                }
                let (ok, at) = Self::place(units, q, range.start, unicode);
                if !ok {
                    q = at;
                    continue;
                }
                q = at;
                let end = range.end.min(n);
                if end == p {
                    q = Self::hop(units, q, unicode);
                    continue;
                }
                items.push(a, Self::cut(a, s, units, p, q), 0).map_err(|Refused| Refused::array(a))?;
                if !Self::room(items.len(), lim) {
                    return Ok(());
                }
                p = end;
                q = end;
            }
        }
        if Self::room(items.len(), lim) {
            items.push(a, Self::cut(a, s, units, p, n), 0).map_err(|Refused| Refused::array(a))?;
        }
        Ok(())
    }

    fn length_from_number(n: f64) -> f64 {
        const I64_SAFE: f64 = 9_223_372_036_854_775_808.0;
        const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
        let n = if n.is_nan() {
            0.0
        } else if n.abs() < I64_SAFE {
            #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "magnitude below 2^63; dropping the fraction is intended")]
            {
                (n as i64) as f64
            }
        } else {
            libm::trunc(n) + 0.0
        };
        n.clamp(0.0, MAX_SAFE_INTEGER)
    }

    fn dollars(s: &str) -> u8 {
        let b = s.as_bytes();
        let mut i = 0;
        let mut kind = 0;
        while i < b.len() {
            if b[i] == b'$' {
                kind = 1;
                if b.get(i + 1) == Some(&b'<') {
                    return 2;
                }
            }
            i += 1;
        }
        kind
    }

    fn set_last<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, i: usize) {
        o.set_at(a.mc, 0, Self::index(i));
    }

    fn find_in(c: &Compiled, s: &str, units: Units<'_>, start: usize, here: bool, stop: &Termination) -> Result<Option<Found>, Error> {
        match units {
            Units::Ascii(_) => Self::find_ascii(c, s, start, here, stop),
            Units::Wide(w) => Self::find(c, w, start, here, stop),
        }
    }

    fn locate(c: &Compiled, s: &str, units: Units<'_>, start: usize, here: bool, stop: &Termination) -> Result<Option<core::ops::Range<usize>>, Error> {
        match units {
            Units::Ascii(_) => Self::span(c, s, start, here, stop),
            Units::Wide(w) => {
                if !c.unicode() {
                    Self::awake(stop)?;
                    if let Some(found) = Self::quickly::<true, _, _>(c, w, start, here, None, stop, |r, _| r)? {
                        return Ok(found);
                    }
                }
                Ok(Self::first_match(c, w, start, stop)?.map(|m| m.range()).filter(|r| !here || r.start == start))
            }
        }
    }

    fn quick_exec<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>, units: Units<'_>) -> Result<Option<Found>, Error> {
        let len = units.len();
        let (global, sticky, found) = Self::with_program(o, |c| {
            let (global, sticky) = (c.global(), c.sticky());
            let last = if global || sticky { Self::length_from_number(last) } else { 0.0 };
            #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
            let fits = last <= len as f64;
            let found = if fits {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked not to exceed the length")]
                let start = last as usize;
                let start = if c.unicode() { Self::whole(start, |i| units.get(i)) } else { start };
                let found = Self::find_in(c, &s, units, start, sticky, a.stop)?;
                if found.is_some() {
                    Self::keep(a, o, s, start, false);
                }
                found
            } else {
                None
            };
            Ok::<_, Error>((global, sticky, found))
        })?;
        if global || sticky {
            Self::set_last(a, o, found.as_ref().map_or(0, |m| m.range.end));
        }
        Ok(found)
    }

    fn seek(text: &str, needle: &str, from: usize) -> Option<usize> {
        let rest = text.get(from..)?;
        Some(from + regress::fast::find_text(rest.as_bytes(), needle.as_bytes())?)
    }

    /// The ASCII builders below know their output length before they write it, and refuse one past [`MAX_STRING_LENGTH`] without building it.
    fn fits(len: usize) -> Result<usize, StringTooLong> {
        if len > MAX_STRING_LENGTH { Err(StringTooLong) } else { Ok(len) }
    }

    fn splice(text: &str, r: core::ops::Range<usize>, repl: &str) -> Result<SmallStr, StringTooLong> {
        Ok(SmallStr::build(Self::fits(text.len() - r.len() + repl.len())?, |out| {
            out.push(&text[..r.start]);
            out.push(repl);
            out.push(&text[r.end..]);
        }))
    }

    /// A search can fail (the isolate is terminating): the second pass then stops and nothing is built.
    fn paint(a: &Scope<'_, '_>, text: &str, repl: &str, find: &impl Fn(usize) -> Result<Option<core::ops::Range<usize>>, Error>) -> Result<Option<SmallStr>, Error> {
        /// So many matches are kept for the second pass, which searches for those after them again.
        const KEPT: usize = 1 << 12;
        let n = text.len();
        let step = |r: &core::ops::Range<usize>| if r.is_empty() { r.end + 1 } else { r.end };
        let (mut at, mut prev, mut len, mut any) = (0, 0, 0, false);
        let mut kept = Vec::new();
        while at <= n
            && let Some(r) = find(at)?
        {
            any = true;
            len += r.start - prev + repl.len();
            prev = r.end;
            at = step(&r);
            if kept.len() < KEPT {
                kept.push(r);
            }
        }
        if !any {
            return Ok(None);
        }
        len += n - prev;
        let len = Self::fits(len).map_err(|StringTooLong| a.string_too_long())?;
        SmallStr::try_build(len, |out| {
            let mut prev = 0;
            let mut put = |r: core::ops::Range<usize>| {
                out.push(&text[prev..r.start]);
                out.push(repl);
                prev = r.end;
                step(&r)
            };
            let all = kept.len() < KEPT;
            let mut at = kept.into_iter().fold(0, |_, r| put(r));
            while !all
                && at <= n
                && let Some(r) = find(at)?
            {
                at = put(r);
            }
            out.push(&text[prev..]);
            Ok(())
        })
        .map(Some)
    }

    fn swap(text: &str, needle: &str, repl: &str) -> Result<Option<SmallStr>, StringTooLong> {
        let Some(first) = Self::seek(text, needle, 0) else { return Ok(None) };
        if let ([from], [to]) = (needle.as_bytes(), repl.as_bytes())
            && from.is_ascii()
            && to.is_ascii()
        {
            return Ok(Some(SmallStr::build(text.len(), |out| out.push_swapped(text, *from, *to))));
        }
        let len = if needle.len() == repl.len() {
            text.len()
        } else {
            let (mut count, mut at) = (0, Some(first));
            while let Some(i) = at {
                count += 1;
                at = Self::seek(text, needle, i + needle.len());
            }
            text.len() - count * needle.len() + count * repl.len()
        };
        Ok(Some(SmallStr::build(Self::fits(len)?, |out| {
            let (mut prev, mut at) = (0, Some(first));
            while let Some(i) = at {
                out.push(&text[prev..i]);
                out.push(repl);
                prev = i + needle.len();
                at = Self::seek(text, needle, prev);
            }
            out.push(&text[prev..]);
        })))
    }

    fn replace_fast<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>, repl: &str) -> Result<Value<'scope>, Error> {
        let text: &str = &s;
        let stop = a.stop;
        let buf = Self::with_program(o, |c| {
            if c.global() {
                let buf = if !c.sticky()
                    && let Some(atom) = c.atom.as_deref()
                {
                    Self::swap(text, atom, repl).map_err(|StringTooLong| a.string_too_long())?
                } else {
                    let sticky = c.sticky();
                    Self::paint(a, text, repl, &|at| Self::span(c, text, at, sticky, stop))?
                };
                Self::set_last(a, o, 0);
                if buf.is_some() {
                    Self::keep(a, o, s, 0, true);
                }
                return Ok(buf);
            }
            let cursor = if c.sticky() { Self::length_from_number(last) } else { 0.0 };
            #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
            let fits = cursor <= text.len() as f64;
            let found = if fits {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked not to exceed the length")]
                let start = cursor as usize;
                let found = Self::span(c, text, start, c.sticky(), stop)?;
                if found.is_some() {
                    Self::keep(a, o, s, start, false);
                }
                found
            } else {
                None
            };
            if c.sticky() {
                Self::set_last(a, o, found.as_ref().map_or(0, |r| r.end));
            }
            found.map(|r| Self::splice(text, r, repl)).transpose().map_err(|StringTooLong| a.string_too_long())
        })?;
        Ok(match buf {
            Some(buf) => a.string_from(&buf, true).into(),
            None => s.into(),
        })
    }

    /// All matches of `o`, which is as it was made, in `s`, or the first if it is not global: what a replacement does with them comes after, and then
    /// `lastIndex` is as it is to be.
    fn all_found<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>) -> Result<Charged<Found>, Error> {
        let units = s.units();
        let (global, unicode) = Self::with_program(o, |c| (c.global(), c.unicode()));
        let stop = a.stop;
        let mut found = Charged::new();
        if global {
            let mut start = 0;
            while start <= units.len() {
                let Some(m) = Self::with_program(o, |c| Self::find_in(c, &s, units, start, c.sticky(), stop))? else { break };
                let next = match (m.range.is_empty(), units) {
                    (false, _) => m.range.end,
                    (true, Units::Ascii(_)) => m.range.end + 1,
                    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "index is far below 2^53")]
                    (true, Units::Wide(w)) => Self::advance(w, m.range.end as f64, unicode) as usize,
                };
                let owns = m.owns();
                found.push(a, m, owns).map_err(|Refused| Refused::string(a))?;
                start = next;
            }
            Self::set_last(a, o, 0);
            if !found.is_empty() {
                Self::keep(a, o, s, 0, true);
            }
        } else if let Some(m) = Self::quick_exec(a, o, last, s, units)? {
            found.push(a, m, 0).map_err(|Refused| Refused::string(a))?;
        }
        Ok(found)
    }

    /// `s` with what `with` gives for each match in its place. None if the function is to get more than the general way can tell without looking up
    /// properties.
    fn replace_called<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>, with: Value<'scope>) -> Result<Option<Value<'scope>>, Error> {
        if Self::with_program(o, |c| c.named) {
            return Ok(None);
        }
        let (found, _charge) = Self::all_found(a, o, last, s)?.into_parts();
        if found.is_empty() {
            return Ok(Some(s.into()));
        }
        let ascii = s.unit_ascii();
        let units = if ascii { Vec::new() } else { s.units().to_vec() };
        let part = |a: &Scope<'scope, '_>, r: &core::ops::Range<usize>| if ascii { a.piece(s, &s[r.clone()]) } else { a.string_units(&units[r.clone()]) };
        // One of these has the text, the other stays empty.
        let (mut text, mut wide) = (j8framework::TextBuilder::new(), Spliced::with_capacity(units.len()));
        let cb = a.callback(with, Value::Undefined);
        let taken = cb.passed().unwrap_or(usize::MAX);
        let mut args = Vec::new();
        let mut next = 0;
        for m in &found {
            args.clear();
            if taken > 0 {
                args.push(part(a, &m.range).into());
            }
            for g in m.groups.iter().take(taken.saturating_sub(1)) {
                args.push(g.as_ref().map_or(Value::Undefined, |r| part(a, r).into()));
            }
            args.extend([Self::index(m.range.start), s.into()]);
            let v = cb.give(a, &args)?;
            let v = match v.kind() {
                ValueKind::String(v) => v,
                _ => a.to_string(v)?,
            };
            let between = next..m.range.start;
            if ascii {
                text.push_str(&s[between]).and_then(|()| text.push_js(&v)).map_err(|StringTooLong| a.string_too_long())?;
            } else {
                wide.put_units(&units[between]).and_then(|()| wide.put(v.units())).map_err(|StringTooLong| a.string_too_long())?;
            }
            next = m.range.end;
        }
        Ok(Some(if ascii {
            text.push_str(&s[next..]).map_err(|StringTooLong| a.string_too_long())?;
            a.built_string(text)?.into()
        } else {
            wide.put_units(&units[next..]).map_err(|StringTooLong| a.string_too_long())?;
            a.try_string_units(&wide.0)?.into()
        }))
    }

    fn quick_replace<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>, with: JsString<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let dollars = Self::dollars(&with);
        if dollars == 2 && Self::with_program(o, |c| c.named) {
            return Ok(None);
        }
        if dollars == 0 && s.unit_ascii() && with.unit_ascii() {
            return Self::replace_fast(a, o, last, s, &with).map(Some);
        }
        let found = Self::all_found(a, o, last, s)?;
        if found.is_empty() {
            return Ok(Some(s.into()));
        }
        let units = s.units().to_vec();
        let template: Vec<u16> = with.encode_utf16().collect();
        let t = Template::read(&template, found[0].groups.len(), false);
        let too_long = |StringTooLong| a.string_too_long();
        let mut captures = Vec::new();
        // Nothing here can be seen by a program, so the result is measured before it is built: one past the length limit costs nothing.
        let mut total = units.len();
        for m in found.iter() {
            let len = match t.plain() {
                Some(text) => text.len(),
                None => {
                    Self::captured(&units, m, &mut captures);
                    Filling { units: &units, position: m.range.start, matched: Taken::Range(&units[m.range.clone()]), captures: &captures, names: &[] }.len(&t)
                }
            };
            total = total.saturating_sub(m.range.len()).saturating_add(len);
        }
        if total > MAX_STRING_LENGTH {
            return Err(a.string_too_long());
        }
        let mut out = Spliced::with_capacity(total);
        let mut next = 0;
        for m in found.iter() {
            let (start, end) = (m.range.start, m.range.end);
            out.put_units(&units[next..start]).map_err(too_long)?;
            if let Some(text) = t.plain() {
                out.put_units(text).map_err(too_long)?;
            } else {
                Self::captured(&units, m, &mut captures);
                Self::fill(a, &mut out, &t, &Filling { units: &units, position: start, matched: Taken::Range(&units[start..end]), captures: &captures, names: &[] })?;
            }
            next = end;
        }
        out.put_units(&units[next..]).map_err(too_long)?;
        Ok(Some(a.try_string_units(&out.0)?.into()))
    }

    fn regexp_exec<'scope>(a: &mut Scope<'scope, '_>, r: Value<'scope>, s: JsString<'scope>) -> Result<Value<'scope>, Error> {
        if let Some((o, last)) = Self::open(a, r, false) {
            return Self::exec_from(a, o, Self::length_from_number(last), s, true);
        }
        let exec = a.get_named(r, "exec")?;
        if a.is_callable(exec) {
            let result = a.call(exec, r, &[s.into()])?;
            if !matches!(result.kind(), ValueKind::Object(_) | ValueKind::Null) {
                return Err(a.throw(ErrorKind::Type, "exec result must be an object or null"));
            }
            return Ok(result);
        }
        let o = Self::this(a, r)?;
        Self::builtin_exec(a, o, s)
    }

    fn exec<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this(a, this)?;
        let s = a.to_string(args.at(0))?;
        if let Some(last) = Self::plain_last(a, o) {
            return Self::exec_from(a, o, Self::length_from_number(last), s, true);
        }
        Self::builtin_exec(a, o, s)
    }

    /// The `lastIndex` of a pattern that has it where it was made with it: in its first slot, whatever it inherits.
    fn plain_last<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>) -> Option<f64> {
        let saved = a.context.regexp_pristine.get().as_ref()?;
        if o.props().shape() != Some(saved.last_index) {
            return None;
        }
        let Slot::Data(last) = o.props().slot(0) else { return None };
        last.as_number()
    }

    /// [`Self::exec`] of a text, which then calls nothing. All that may stop it comes before it writes `lastIndex`.
    fn exec1<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        let s = args.at(0).as_string()?;
        let o = this.as_object().filter(|o| o.regexp().is_some())?;
        let last = Self::plain_last(a, o)?;
        if Self::with_program(o, Compiled::indices) {
            return None;
        }
        Self::exec_from(a, o, Self::length_from_number(last), s, true).ok()
    }

    fn test1<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, arg: Value<'scope>) -> Option<Value<'scope>> {
        let s = arg.as_string()?;
        let (o, last) = Self::open(a, this, false)?;
        Self::fast_test(a, o, last, s).ok().map(Value::from)
    }

    fn test<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let s = a.to_string(args.at(0))?;
        if let Some((o, last)) = Self::open(a, r, false) {
            return Ok(Self::fast_test(a, o, last, s)?.into());
        }
        Ok((Self::regexp_exec(a, r, s)? != Value::Null).into())
    }

    fn fast_test<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, last: f64, s: JsString<'scope>) -> Result<bool, Error> {
        Self::with_program(o, |c| {
            if !c.global() && !c.sticky() {
                let found = Self::locate(c, &s, s.units(), 0, false, a.stop)?.is_some();
                if found {
                    Self::keep(a, o, s, 0, false);
                }
                return Ok(found);
            }
            let units = s.units();
            let len = units.len();
            let cursor = Self::length_from_number(last);
            #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
            let fits = cursor <= len as f64;
            let found = if fits {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked not to exceed the length")]
                let start = cursor as usize;
                let start = if c.unicode() { Self::whole(start, |i| units.get(i)) } else { start };
                let found = Self::locate(c, &s, units, start, c.sticky(), a.stop)?;
                if found.is_some() {
                    Self::keep(a, o, s, start, false);
                }
                found
            } else {
                None
            };
            Self::set_last(a, o, found.as_ref().map_or(0, |r| r.end));
            Ok(found.is_some())
        })
    }

    fn to_string<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let p = a.get_named(r, "source")?;
        let p = a.to_string(p)?;
        let f = a.get_named(r, "flags")?;
        let f = a.to_string(f)?;
        Ok(a.string(&alloc::format!("/{}/{}", &**p, &**f)).into())
    }

    fn escape_pattern(source: &str) -> String {
        if source.is_empty() {
            return String::from("(?:)");
        }
        let mut out = String::new();
        let mut escaped = false;
        let mut in_class = false;
        for c in source.chars() {
            match c {
                '/' if !escaped && !in_class => out.push_str("\\/"),
                '\n' => out.push_str(if escaped { "n" } else { "\\n" }),
                '\r' => out.push_str(if escaped { "r" } else { "\\r" }),
                '\u{2028}' => out.push_str(if escaped { "u2028" } else { "\\u2028" }),
                '\u{2029}' => out.push_str(if escaped { "u2029" } else { "\\u2029" }),
                _ => out.push(c),
            }
            if !escaped {
                match c {
                    '[' => in_class = true,
                    ']' => in_class = false,
                    _ => {}
                }
            }
            escaped = c == '\\' && !escaped;
        }
        out
    }

    fn source<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(o) = this.as_object()
            && ScopeLocal::ptr_eq(o, a.context.regexp_proto)
        {
            return Ok(a.string("(?:)").into());
        }
        let o = Self::this(a, this)?;
        let pattern = Self::data(o).0;
        if pattern.lone_surrogates() {
            let s = Self::escape_pattern(&pattern.source_text());
            return Ok(match j8framework::HiddenSurrogates::reveal(&s) {
                Some(units) => a.string_units(&units),
                None => a.string(&s),
            }
            .into());
        }
        let s = Self::escape_pattern(&pattern);
        Ok(a.string(&s).into())
    }

    fn flags<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let mut out = String::new();
        for (c, name) in FLAG_PROPERTIES {
            let v = a.get_named(r, name)?;
            if a.to_boolean(v) {
                out.push(c);
            }
        }
        Ok(a.string(&out).into())
    }

    fn flag<'scope, const C: char>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let Some(o) = this.as_object() else { return Err(a.throw(ErrorKind::Type, "RegExp flag getter called on a non-object")) };
        match Self::regexp(this) {
            Some(r) => Ok(Self::with_program(r, |c| c.has(C)).into()),
            None if ScopeLocal::ptr_eq(o, a.context.regexp_proto) => Ok(Value::Undefined),
            None => Err(a.throw(ErrorKind::Type, "RegExp flag getter called on an incompatible receiver")),
        }
    }

    fn get_flags<'scope>(a: &mut Scope<'scope, '_>, r: Value<'scope>) -> Result<String, Error> {
        let f = a.get_named(r, "flags")?;
        Ok(String::from(&**a.to_string(f)?))
    }

    fn builtin_bits<'scope>(a: &Scope<'scope, '_>, r: Value<'scope>) -> Option<u16> {
        let o = Self::regexp(r)?;
        let saved = a.context.regexp_pristine.get().as_ref()?;
        if o.props().shape() != Some(saved.last_index) || o.proto().is_none_or(|p| !ScopeLocal::ptr_eq(p, a.context.regexp_proto)) {
            return None;
        }
        let props = a.context.regexp_proto.get().props();
        let intact = props.shape() == Some(saved.shape) && props.same_words(&saved.words);
        intact.then(|| Self::with_program(o, |c| c.flags))
    }

    fn advance(units: &[u16], index: f64, unicode: bool) -> f64 {
        if !unicode {
            return index + 1.0;
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "index is non-negative")]
        let i = index as usize;
        let lead = units.get(i).copied();
        let trail = units.get(i + 1).copied();
        match (lead, trail) {
            (Some(l), Some(t)) if (0xd800..0xdc00).contains(&l) && (0xdc00..0xe000).contains(&t) => index + 2.0,
            _ => index + 1.0,
        }
    }

    fn step_last_index<'scope>(a: &mut Scope<'scope, '_>, r: Value<'scope>, units: &[u16], unicode: bool) -> Result<(), Error> {
        let li = a.get_named(r, "lastIndex")?;
        let this_index = a.to_length(li)?;
        a.set_named(r, "lastIndex", Self::advance(units, this_index, unicode).into())
    }

    fn match_symbol<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let raw = args.at(0);
        if raw.as_object().is_none()
            && let Some((o, last)) = Self::open(a, r, true)
        {
            let s = match raw.kind() {
                ValueKind::String(s) => s,
                _ => a.to_string(raw)?,
            };
            return Self::fast_match(a, o, last, s);
        }
        let s = a.to_string(raw)?;
        let (global, unicode) = if let Some(bits) = Self::builtin_bits(a, r) {
            (Compiled::on(bits, Compiled::GLOBAL), Compiled::on(bits, Compiled::UNICODE | Compiled::UNICODE_SETS))
        } else {
            let flags = Self::get_flags(a, r)?;
            (flags.contains('g'), flags.contains('u') || flags.contains('v'))
        };
        if !global {
            return Self::regexp_exec(a, r, s);
        }
        a.set_named(r, "lastIndex", 0.0.into())?;
        let units = s.units().to_wide();
        let arr = a.array(Vec::new());
        let mut n = 0.0;
        loop {
            let result = Self::regexp_exec(a, r, s)?;
            if result == Value::Null {
                return Ok(if n == 0.0 { Value::Null } else { arr.into() });
            }
            let m = a.get_index(result, 0.0)?;
            let m = a.to_string(m)?;
            a.create_index(arr, n, m.into())?;
            if m.is_empty() {
                Self::step_last_index(a, r, &units, unicode)?;
            }
            n += 1.0;
        }
    }

    fn match_all_symbol<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let s = a.to_string(args.at(0))?;
        let default = a.context.global.own(a.mc, "RegExp").unwrap_or_default();
        let ctor = Buffers::species_constructor(a, r, default)?;
        let flags = Self::get_flags(a, r)?;
        let f = a.string(&flags);
        let matcher = a.construct(ctor, &[r, f.into()], ctor)?;
        let li = a.get_named(r, "lastIndex")?;
        let last = a.to_length(li)?;
        a.set_named(matcher, "lastIndex", last.into())?;
        let Some(matcher) = matcher.as_object() else { return Err(a.throw(ErrorKind::Type, "species constructor returned a non-object")) };
        let kind = ObjectKind::RegExpStringIterator { matcher, string: s, global: flags.contains('g'), unicode: flags.contains('u') || flags.contains('v'), done: false };
        Ok(ObjectData { kind, proto: Some(a.context.regexp_string_iterator_proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn string_iterator_next<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let Some(o) = this.as_object().filter(|o| matches!(o.borrow().kind, ObjectKind::RegExpStringIterator { .. })) else {
            return Err(a.throw(ErrorKind::Type, "%RegExpStringIterator%.next called on an incompatible receiver"));
        };
        let found = Self::string_iterator_step(a, o)?;
        Ok(a.iter_result(found.unwrap_or_default(), found.is_none()).into())
    }

    /// The next match of the iterator `o`, if there is one and it is such an iterator.
    fn string_iterator_step<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let ObjectKind::RegExpStringIterator { matcher, string: s, global, unicode, done: false } = o.borrow().kind else { return Ok(None) };
        let finish = |a: &mut Scope<'scope, '_>| {
            if let ObjectKind::RegExpStringIterator { done, .. } = &mut o.borrow_mut(a.mc).kind {
                *done = true;
            }
        };
        let m = Self::regexp_exec(a, matcher.into(), s)?;
        if m == Value::Null {
            finish(a);
            return Ok(None);
        }
        if global {
            let text = a.get_index(m, 0.0)?;
            if a.to_string(text)?.is_empty() {
                let units = s.units().to_wide();
                Self::step_last_index(a, matcher.into(), &units, unicode)?;
            }
        } else {
            finish(a);
        }
        Ok(Some(m))
    }

    /// The captures of match `m` of `units`, in `captures`.
    fn captured<'u>(units: &'u [u16], m: &Found, captures: &mut Vec<Option<Taken<'u, '_>>>) {
        captures.clear();
        captures.extend(m.groups.iter().map(|g| g.clone().map(|r| Taken::Range(&units[r]))));
    }

    /// The values of the named groups template `t` uses, read from the match's groups object in template order (GetSubstitution reads each one when
    /// it comes to it; nothing else it does can be seen by a program, so reading them first gives the same result).
    fn names<'scope>(a: &mut Scope<'scope, '_>, t: &Template<'_>, groups: Value<'scope>) -> Result<Vec<Option<JsString<'scope>>>, Error> {
        let mut names = Vec::with_capacity(t.names);
        for p in &t.pieces {
            if let Piece::Named(r) = p {
                let name = String::from_utf16_lossy(&t.text[r.clone()]);
                let v = a.get_named(groups, &name)?;
                names.push(if v == Value::Undefined { None } else { Some(a.to_string(v)?) });
            }
        }
        Ok(names)
    }

    /// Writes the replacement template `t` makes for one match onto `out` (GetSubstitution). It is measured first and refused with a RangeError,
    /// none of it written, when it would take `out` past the string length limit: a short template that repeats a long match many times costs
    /// nothing before it is refused.
    fn fill(a: &Scope<'_, '_>, out: &mut Spliced, t: &Template<'_>, f: &Filling<'_, '_>) -> Result<(), Error> {
        let len = f.len(t);
        if len > out.room() {
            return Err(a.string_too_long());
        }
        out.0.reserve(len);
        for u in f.texts(t) {
            out.put(u).map_err(|StringTooLong| a.string_too_long())?;
        }
        Ok(())
    }

    fn replace_quick<'scope>(a: &mut Scope<'scope, '_>, rx: JsObject<'scope>, last: f64, s: JsString<'scope>, with: Value<'scope>) -> Result<Option<Value<'scope>>, Error> {
        if a.is_callable(with) {
            return Self::replace_called(a, rx, last, s, with);
        }
        if with.as_object().is_some() {
            return Ok(None);
        }
        let w = a.to_string(with)?;
        match Self::quick_replace(a, rx, last, s, w)? {
            Some(v) => Ok(Some(v)),
            None => Ok(Some(Self::replace_general(a, rx.into(), s, w.into())?)),
        }
    }

    fn replace_general<'scope>(a: &mut Scope<'scope, '_>, r: Value<'scope>, s: JsString<'scope>, mut with: Value<'scope>) -> Result<Value<'scope>, Error> {
        let functional = a.is_callable(with);
        if !functional {
            with = a.to_string(with)?.into();
        }
        let units = s.units().to_wide();
        let flags = Self::get_flags(a, r)?;
        let global = flags.contains('g');
        let unicode = flags.contains('u') || flags.contains('v');
        if global {
            a.set_named(r, "lastIndex", 0.0.into())?;
        }
        let mut results = Charged::new();
        loop {
            let result = Self::regexp_exec(a, r, s)?;
            if result == Value::Null {
                break;
            }
            results.push(a, result, 0).map_err(|Refused| Refused::string(a))?;
            if !global {
                break;
            }
            let m = a.get_index(result, 0.0)?;
            if a.to_string(m)?.is_empty() {
                Self::step_last_index(a, r, &units, unicode)?;
            }
        }
        let template: Vec<u16> = if functional { Vec::new() } else { a.to_string(with)?.encode_utf16().collect() };
        let (results, _charge) = results.into_parts();
        let cb = a.callback(with, Value::Undefined);
        let mut out = Spliced::with_capacity(units.len());
        let mut next = 0;
        for result in results {
            let len = a.length_of_array_like(result)?;
            let n_captures = (len - 1.0).max(0.0);
            let matched = a.get_index(result, 0.0)?;
            let matched = a.to_string(matched)?;
            let pos = a.get_named(result, "index")?;
            let pos = a.to_integer_or_infinity(pos)?;
            #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
            let pos = pos.clamp(0.0, units.len() as f64);
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, length]")]
            let position = pos as usize;
            let mut captures: Vec<Option<JsString<'scope>>> = Vec::new();
            let mut k = 1.0;
            while k <= n_captures {
                let c = a.get_index(result, k)?;
                captures.push(if c == Value::Undefined { None } else { Some(a.to_string(c)?) });
                k += 1.0;
            }
            let named = a.get_named(result, "groups")?;
            let replacement = if functional {
                let mut call_args = alloc::vec![matched.into()];
                call_args.extend(captures.iter().map(|c| c.map_or(Value::Undefined, Value::from)));
                call_args.push(pos.into());
                call_args.push(s.into());
                if named != Value::Undefined {
                    call_args.push(named);
                }
                let v = cb.give(a, &call_args)?;
                Ok(a.to_string(v)?)
            } else {
                let named = if named == Value::Undefined { named } else { a.to_object(named)?.into() };
                let t = Template::read(&template, captures.len(), named != Value::Undefined);
                let names = Self::names(a, &t, named)?;
                Err((t, names))
            };
            if position >= next {
                out.put_units(&units[next..position]).map_err(|StringTooLong| a.string_too_long())?;
                match replacement {
                    Ok(r) => out.put(r.units()).map_err(|StringTooLong| a.string_too_long())?,
                    Err((t, names)) => {
                        let captures: Vec<Option<Taken<'_, 'scope>>> = captures.iter().map(|c| c.map(Taken::Text)).collect();
                        Self::fill(a, &mut out, &t, &Filling { units: &units, position, matched: Taken::Text(matched), captures: &captures, names: &names })?;
                    }
                }
                next = (position + matched.utf16_len()).min(units.len());
            }
        }
        if next < units.len() {
            out.put_units(&units[next..]).map_err(|StringTooLong| a.string_too_long())?;
        }
        Ok(a.try_string_units(&out.0)?.into())
    }

    fn replace_symbol<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let raw = args.at(0);
        let with = args.at(1);
        if raw.as_object().is_none()
            && let Some((o, last)) = Self::open(a, r, true)
        {
            let s = match raw.kind() {
                ValueKind::String(s) => s,
                _ => a.to_string(raw)?,
            };
            if let Some(v) = Self::replace_quick(a, o, last, s, with)? {
                return Ok(v);
            }
            return Self::replace_general(a, r, s, with);
        }
        let s = a.to_string(raw)?;
        Self::replace_general(a, r, s, with)
    }

    fn search_symbol<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let raw = args.at(0);
        if raw.as_object().is_none()
            && let Some((o, _)) = Self::open(a, r, false)
        {
            let s = match raw.kind() {
                ValueKind::String(s) => s,
                _ => a.to_string(raw)?,
            };
            return Self::fast_search(a, o, s);
        }
        let s = a.to_string(raw)?;
        let previous = a.get_named(r, "lastIndex")?;
        if !previous.same_value(0.0.into()) {
            a.set_named(r, "lastIndex", 0.0.into())?;
        }
        let result = Self::regexp_exec(a, r, s)?;
        let current = a.get_named(r, "lastIndex")?;
        if !current.same_value(previous) {
            a.set_named(r, "lastIndex", previous)?;
        }
        if result == Value::Null {
            return Ok((-1.0).into());
        }
        a.get_named(result, "index")
    }

    fn split_symbol<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::this_object(a, this)?;
        let raw = args.at(0);
        let limit = args.at(1);
        if raw.as_object().is_none()
            && let Some((o, _)) = Self::open(a, r, true)
            && Self::species_builtin(a)
        {
            let s = match raw.kind() {
                ValueKind::String(s) => s,
                _ => a.to_string(raw)?,
            };
            if let Some(lim) = Self::split_limit(a, limit)? {
                return Self::fast_split(a, o, s, lim);
            }
        }
        let s = a.to_string(raw)?;
        let default = a.context.global.own(a.mc, "RegExp").unwrap_or_default();
        let ctor = Buffers::species_constructor(a, r, default)?;
        let (unicode, new_flags) = if let Some(bits) = Self::builtin_bits(a, r) {
            let flags = Compiled::text(bits);
            (Compiled::on(bits, Compiled::UNICODE | Compiled::UNICODE_SETS), if Compiled::on(bits, Compiled::STICKY) { flags } else { alloc::format!("{flags}y") })
        } else {
            let flags = Self::get_flags(a, r)?;
            (flags.contains('u') || flags.contains('v'), if flags.contains('y') { flags } else { alloc::format!("{flags}y") })
        };
        let nf = a.string(&new_flags);
        let splitter = a.construct(ctor, &[r, nf.into()], ctor)?;
        let arr = a.array(Vec::new());
        let lim = match args.at(1).kind() {
            ValueKind::Undefined => MAX_SPLIT,
            v => f64::from(a.to_uint32(Value::from(v))?),
        };
        if lim == 0.0 {
            return Ok(arr.into());
        }
        let units = s.units().to_wide();
        #[expect(clippy::cast_precision_loss, reason = "string length is far below 2^53")]
        let size = units.len() as f64;
        if units.is_empty() {
            if Self::regexp_exec(a, splitter, s)? == Value::Null {
                a.create_index(arr, 0.0, s.into())?;
            }
            return Ok(arr.into());
        }
        let slice = |a: &Scope<'scope, '_>, from: f64, to: f64| {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "index is in [0, length]")]
            let (f, t) = (from as usize, to as usize);
            Self::text(a, &units, Some(f..t.max(f)))
        };
        let mut n = 0.0;
        let (mut p, mut q) = (0.0, 0.0);
        while q < size {
            a.set_named(splitter, "lastIndex", q.into())?;
            let z = Self::regexp_exec(a, splitter, s)?;
            if z == Value::Null {
                q = Self::advance(&units, q, unicode);
                continue;
            }
            let e = a.get_named(splitter, "lastIndex")?;
            let e = a.to_length(e)?.min(size);
            if e == p {
                q = Self::advance(&units, q, unicode);
                continue;
            }
            let t = slice(a, p, q);
            a.create_index(arr, n, t)?;
            n += 1.0;
            if n == lim {
                return Ok(arr.into());
            }
            p = e;
            let count = a.length_of_array_like(z)?;
            let mut i = 1.0;
            while i < count {
                let c = a.get_index(z, i)?;
                a.create_index(arr, n, c)?;
                n += 1.0;
                if n == lim {
                    return Ok(arr.into());
                }
                i += 1.0;
            }
            q = p;
        }
        let t = slice(a, p, size);
        a.create_index(arr, n, t)?;
        Ok(arr.into())
    }

    fn species<'scope>(_: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(this)
    }

    fn escape<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let ValueKind::String(s) = args.at(0).kind() else { return Err(a.throw(ErrorKind::Type, "RegExp.escape requires a string")) };
        let mut out = String::new();
        for (i, c) in char::decode_utf16(s.encode_utf16()).enumerate() {
            let c = match c {
                Ok(c) => c,
                Err(e) => {
                    let _ = write!(out, "\\u{:04x}", e.unpaired_surrogate());
                    continue;
                }
            };
            match c {
                _ if i == 0 && c.is_ascii_alphanumeric() => _ = write!(out, "\\x{:02x}", u32::from(c)),
                '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                    out.push('\\');
                    out.push(c);
                }
                ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\'' | '`' | '"' => _ = write!(out, "\\x{:02x}", u32::from(c)),
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\u{b}' => out.push_str("\\v"),
                '\u{c}' => out.push_str("\\f"),
                '\r' => out.push_str("\\r"),
                ' ' => out.push_str("\\x20"),
                _ if Strings::is_space(c) => {
                    let unit = u32::from(c);
                    _ = if unit < 0x100 { write!(out, "\\x{unit:02x}") } else { write!(out, "\\u{unit:04x}") };
                }
                _ => out.push(c),
            }
        }
        Ok(a.try_string(&out)?.into())
    }

    fn subject<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>) -> Result<Value<'scope>, Error> {
        if this.is_nullish() {
            return Err(a.throw(ErrorKind::Type, "String.prototype method called on null or undefined"));
        }
        Ok(this)
    }

    fn method_of<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, sym: j8framework::JsSymbol<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let f = a.get_symbol(v, sym, v)?;
        if f.is_nullish() && !f.is_document_all() {
            return Ok(None);
        }
        if !a.is_callable(f) {
            let t = a.describe(f);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not a function")));
        }
        Ok(Some(f))
    }

    fn dispatch<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, arg: Value<'scope>, sym: j8framework::JsSymbol<'scope>, flags: Value<'scope>) -> Result<Value<'scope>, Error> {
        let o = Self::subject(a, this)?;
        if a.as_any_object(arg).is_some()
            && let Some(f) = Self::method_of(a, arg, sym)?
        {
            return a.call(f, arg, &[o]);
        }
        let s = a.to_string(o)?;
        let rx = Self::create(a, arg, flags)?;
        let f = a.get_symbol(rx.into(), sym, rx.into())?;
        a.call(f, rx.into(), &[s.into()])
    }

    fn string_match<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let recv = Self::subject(a, this)?;
        if let Some((rx, last, s)) = Self::prepared(a, recv, args.at(0), true, SYM_MATCH)? {
            return Self::fast_match(a, rx, last, s);
        }
        Self::dispatch(a, this, args.at(0), a.context.symbols.match_, Value::Undefined)
    }

    fn search<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let recv = Self::subject(a, this)?;
        if let Some((rx, _, s)) = Self::prepared(a, recv, args.at(0), false, SYM_SEARCH)? {
            return Self::fast_search(a, rx, s);
        }
        Self::dispatch(a, this, args.at(0), a.context.symbols.search, Value::Undefined)
    }

    fn require_global<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, method: &str) -> Result<(), Error> {
        if Self::is_regexp(a, v)? {
            let flags = a.get_named(v, "flags")?;
            if flags.is_nullish() {
                return Err(a.throw(ErrorKind::Type, "flags is null or undefined"));
            }
            if !a.to_string(flags)?.contains('g') {
                return Err(a.throw(ErrorKind::Type, &alloc::format!("String.prototype.{method} called with a non-global RegExp argument")));
            }
        }
        Ok(())
    }

    fn match_all<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let arg = args.at(0);
        let recv = Self::subject(a, this)?;
        if a.as_any_object(arg).is_some()
            && !matches!(recv.kind(), ValueKind::Object(_))
            && let Some((rx, _)) = Self::open(a, arg, true)
            && Self::symbol_holds(a, SYM_MATCH_ALL)
            && Self::symbol_holds(a, SYM_MATCH)
        {
            if !Self::with_program(rx, Compiled::global) {
                return Err(a.throw(ErrorKind::Type, "String.prototype.matchAll called with a non-global RegExp argument"));
            }
            let s = match recv.kind() {
                ValueKind::String(s) => s,
                _ => a.to_string(recv)?,
            };
            return Self::match_all_symbol(a, arg, &[s.into()]);
        }
        if a.as_any_object(arg).is_some() {
            Self::require_global(a, arg, "matchAll")?;
        }
        let g = a.string("g");
        Self::dispatch(a, this, arg, a.context.symbols.match_all, g.into())
    }

    fn replace_impl<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], all: bool) -> Result<Value<'scope>, Error> {
        let o = Self::subject(a, this)?;
        let (search, with) = (args.at(0), args.at(1));
        if a.as_any_object(search).is_some() {
            if all {
                Self::require_global(a, search, "replaceAll")?;
            }
            if let Some((rx, last, s)) = Self::prepared(a, o, search, true, SYM_REPLACE)?
                && let Some(v) = Self::replace_quick(a, rx, last, s, with)?
            {
                return Ok(v);
            }
            if let Some(f) = Self::method_of(a, search, a.context.symbols.replace)? {
                return a.call(f, search, &[o, with]);
            }
        }
        let s = a.to_string(o)?;
        let needle = a.to_string(search)?;
        if !a.is_callable(with) {
            let repl = a.to_string(with)?;
            if s.unit_ascii() && needle.unit_ascii() && repl.unit_ascii() && Self::dollars(&repl) == 0 {
                return Self::replace_ascii(a, s, &needle, &repl, all).map_err(|_| a.string_too_long());
            }
            if !needle.is_empty() && !s.lone_surrogates() && !needle.lone_surrogates() && !repl.lone_surrogates() && Self::dollars(&repl) == 0 {
                return Self::replace_plain(a, s, &needle, repl, all);
            }
            return Self::replace_pattern(a, s, needle, repl.into(), false, all);
        }
        Self::replace_pattern(a, s, needle, with, true, all)
    }

    fn replace_gaps<'scope>(a: &Scope<'scope, '_>, text: &str, repl: &str, all: bool) -> Result<Value<'scope>, StringTooLong> {
        if !all {
            return Ok(a.string_from(&Self::splice(text, 0..0, repl)?, true).into());
        }
        let len = repl.len().checked_mul(text.len() + 1).and_then(|n| n.checked_add(text.len())).ok_or(StringTooLong)?;
        let buf = SmallStr::build(Self::fits(len)?, |out| {
            for i in 0..text.len() {
                out.push(repl);
                out.push(&text[i..=i]);
            }
            out.push(repl);
        });
        Ok(a.string_from(&buf, true).into())
    }

    fn replace_ascii<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, needle: &str, repl: &str, all: bool) -> Result<Value<'scope>, StringTooLong> {
        let text: &str = &s;
        if needle.is_empty() {
            if repl.is_empty() {
                return Ok(s.into());
            }
            return Self::replace_gaps(a, text, repl, all);
        }
        let buf = if all { Self::swap(text, needle, repl)? } else { Self::seek(text, needle, 0).map(|p| Self::splice(text, p..p + needle.len(), repl)).transpose()? };
        Ok(match buf {
            Some(buf) => a.string_from(&buf, true).into(),
            None => s.into(),
        })
    }

    /// The replacement for texts that are not all ASCII, without lone surrogates and with nothing to fill in. Their UTF-8 is searched and the pieces
    /// around the matches are put together as they are kept, in UTF-8 and UTF-16. Both start a character at the same places, so a match is never inside one.
    fn replace_plain<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, needle: &JsStr<'scope>, repl: JsString<'scope>, all: bool) -> Result<Value<'scope>, Error> {
        let text: &str = &s;
        let Some(first) = Self::seek(text, needle, 0) else { return Ok(s.into()) };
        let (mut found, mut at) = (Charged::new(), Some(first));
        while let Some(p) = at {
            found.push(a, p, 0).map_err(|Refused| Refused::string(a))?;
            at = if all { Self::seek(text, needle, p + needle.byte_len()) } else { None };
        }
        Ok(a.replace_places(&s, &found, needle, &repl)?.into())
    }

    fn replace_pattern<'scope>(a: &mut Scope<'scope, '_>, s: JsString<'scope>, needle: JsString<'scope>, with: Value<'scope>, functional: bool, all: bool) -> Result<Value<'scope>, Error> {
        let units = s.units().to_wide();
        let needle_units: Vec<u16> = needle.encode_utf16().collect();
        let template: Vec<u16> = if functional { Vec::new() } else { a.to_string(with)?.encode_utf16().collect() };
        let mut positions = Charged::new();
        let mut at = Strings::find(&units, &needle_units, 0);
        while let Some(p) = at {
            positions.push(a, p, 0).map_err(|Refused| Refused::string(a))?;
            if !all {
                break;
            }
            at = Strings::find(&units, &needle_units, p + needle_units.len().max(1));
        }
        let t = Template::read(&template, 0, false);
        let filling = |p: usize| Filling { units: &units, position: p, matched: Taken::Range(&needle_units), captures: &[], names: &[] };
        let mut total = units.len();
        if !functional {
            // A template's replacements are measured before any is made: one past the length limit costs nothing.
            for &p in positions.iter() {
                let len = t.plain().map_or_else(|| filling(p).len(&t), <[u16]>::len);
                total = total.saturating_sub(needle_units.len()).saturating_add(len);
            }
            if total > MAX_STRING_LENGTH {
                return Err(a.string_too_long());
            }
        }
        let mut out = Spliced::with_capacity(total);
        let mut end = 0;
        let cb = a.callback(with, Value::Undefined);
        for &p in positions.iter() {
            out.put_units(&units[end..p]).map_err(|StringTooLong| a.string_too_long())?;
            if functional {
                let v = cb.give(a, &[needle.into(), Self::index(p), s.into()])?;
                let r = a.to_string(v)?;
                out.put(r.units()).map_err(|StringTooLong| a.string_too_long())?;
            } else if let Some(text) = t.plain() {
                out.put_units(text).map_err(|StringTooLong| a.string_too_long())?;
            } else {
                Self::fill(a, &mut out, &t, &filling(p))?;
            }
            end = p + needle_units.len();
        }
        out.put_units(&units[end.min(units.len())..]).map_err(|StringTooLong| a.string_too_long())?;
        Ok(a.try_string_units(&out.0)?.into())
    }

    fn replace2<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, search: Value<'scope>, with: Value<'scope>) -> Option<Value<'scope>> {
        let (rx, last) = Self::open(a, search, true)?;
        let s = this.as_string()?;
        let repl = with.as_string()?;
        if Self::dollars(&repl) != 0 || !s.unit_ascii() || !repl.unit_ascii() || !Self::symbol_holds(a, SYM_REPLACE) {
            return None;
        }
        Self::replace_fast(a, rx, last, s, &repl).ok()
    }

    fn replace<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::replace_impl(a, this, args, false)
    }

    fn replace_all<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::replace_impl(a, this, args, true)
    }

    fn split<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::subject(a, this)?;
        let sep = args.at(0);
        if let Some((rx, _, s)) = Self::prepared(a, o, sep, true, SYM_SPLIT)?
            && Self::species_builtin(a)
            && let Some(lim) = Self::split_limit(a, args.at(1))?
        {
            return Self::fast_split(a, rx, s, lim);
        }
        if a.as_any_object(sep).is_some()
            && let Some(f) = Self::method_of(a, sep, a.context.symbols.split)?
        {
            return a.call(f, sep, &[o, args.at(1)]);
        }
        Strings::split(a, this, args)
    }
}

impl<'scope> Installer<'_, 'scope> {
    pub(crate) fn regexp(&mut self) {
        let r = self.context;
        let proto = r.regexp_proto;
        let ctor = self.adopt_constructor(r.regexp_ctor, "RegExp", Regexps::construct, proto, 2);
        self.method(ctor, "escape", Regexps::escape, 1);
        let species = r.named_native(self.mc, Regexps::species, "get [Symbol.species]", 0);
        ctor.borrow_mut(self.mc).define_symbol(r.symbols.species, Property { slot: Slot::Accessor { get: Some(species), set: None }, enumerable: false, writable: false, configurable: true });
        let parts: [(&[&str], j8framework::NativeFn); 13] = [
            (&["lastMatch", "$&"], Regexps::last_group::<0>),
            (&["$1"], Regexps::last_group::<1>),
            (&["$2"], Regexps::last_group::<2>),
            (&["$3"], Regexps::last_group::<3>),
            (&["$4"], Regexps::last_group::<4>),
            (&["$5"], Regexps::last_group::<5>),
            (&["$6"], Regexps::last_group::<6>),
            (&["$7"], Regexps::last_group::<7>),
            (&["$8"], Regexps::last_group::<8>),
            (&["$9"], Regexps::last_group::<9>),
            (&["lastParen", "$+"], Regexps::last_paren),
            (&["leftContext", "$`"], Regexps::left_context),
            (&["rightContext", "$'"], Regexps::right_context),
        ];
        for (names, f) in parts {
            for name in names {
                self.getter(ctor, name, f);
            }
        }
        for name in ["input", "$_"] {
            let get = r.named_native(self.mc, Regexps::last_input, &alloc::format!("get {name}"), 0);
            let set = r.named_native(self.mc, Regexps::set_last_input, &alloc::format!("set {name}"), 1);
            ctor.define(self.mc, name, Property { slot: Slot::Accessor { get: Some(get), set: Some(set) }, enumerable: false, writable: false, configurable: true });
        }
        self.method(proto, "exec", Regexps::exec, 1);
        self.quick(proto, "exec", Regexps::exec1);
        self.method(proto, "test", Regexps::test, 1);
        self.quick(proto, "test", |a, this, args| Regexps::test1(a, this, *args.first()?));
        self.method(proto, "toString", Regexps::to_string, 0);
        self.method(proto, "compile", Regexps::compile_method, 2);
        self.getter(proto, "source", Regexps::source);
        self.getter(proto, "flags", Regexps::flags);
        let flags: [(&str, j8framework::NativeFn); 8] = [
            ("hasIndices", Regexps::flag::<'d'>),
            ("global", Regexps::flag::<'g'>),
            ("ignoreCase", Regexps::flag::<'i'>),
            ("multiline", Regexps::flag::<'m'>),
            ("dotAll", Regexps::flag::<'s'>),
            ("unicode", Regexps::flag::<'u'>),
            ("unicodeSets", Regexps::flag::<'v'>),
            ("sticky", Regexps::flag::<'y'>),
        ];
        for (name, f) in flags {
            self.getter(proto, name, f);
        }
        let symbols: [(j8framework::JsSymbol<'scope>, j8framework::NativeFn, u32); 5] = [
            (r.symbols.match_, Regexps::match_symbol, 1),
            (r.symbols.match_all, Regexps::match_all_symbol, 1),
            (r.symbols.replace, Regexps::replace_symbol, 2),
            (r.symbols.search, Regexps::search_symbol, 1),
            (r.symbols.split, Regexps::split_symbol, 2),
        ];
        let methods = symbols.map(|(sym, f, n)| r.symbol_method(self.mc, proto, sym, f, n));
        let last_index = {
            let sample = ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(self.mc);
            sample.define(self.mc, "lastIndex", Property { slot: Slot::Data(0.0.into()), enumerable: false, writable: true, configurable: false });
            sample.props().shape().expect("a lastIndex shape")
        };
        let pristine = {
            let d = proto.borrow();
            let names = ["exec", "flags", "hasIndices", "global", "ignoreCase", "multiline", "dotAll", "unicode", "unicodeSets", "sticky"];
            let mut words = [(0u16, Value::Undefined); 10];
            let mut complete = true;
            for (slot, name) in words.iter_mut().zip(names) {
                let Some(i) = d.object().props().position(name) else {
                    complete = false;
                    break;
                };
                let Ok(index) = u16::try_from(i) else {
                    complete = false;
                    break;
                };
                let Some(v) = d.object().props().word(i) else {
                    complete = false;
                    break;
                };
                *slot = (index, v);
            }
            let constructor = d.object().props().position("constructor").and_then(|i| {
                let index = u16::try_from(i).ok()?;
                Some((index, d.object().props().word(i)?))
            });
            let found = ObjectData::array(self.mc, r.array_proto);
            for name in ["index", "input", "groups"] {
                found.set(self.mc, name, Value::Undefined);
            }
            match (complete, constructor, d.object().props().shape()) {
                (true, Some(constructor), Some(shape)) => found.props().shape().map(|found| j8framework::RegExpPristine { shape, last_index, words, constructor, methods, species, found }),
                _ => None,
            }
        };
        r.regexp_pristine.set(self.mc, pristine);
        r.regexp_literal.set(self.mc, j8framework::Static(Some(Regexps::literal)));
        self.direct(Regexps::test, j8framework::FastCall::A1(Regexps::test1), j8framework::FastOut::Bool);
        self.direct(Regexps::replace, j8framework::FastCall::A2(Regexps::replace2), j8framework::FastOut::Value);
        self.method(r.regexp_string_iterator_proto, "next", Regexps::string_iterator_next, 0);
        self.builtin_next(5, r.regexp_string_iterator_proto, |a, o| Regexps::string_iterator_step(a, o), None);
        let s = r.string_proto;
        self.method(s, "match", Regexps::string_match, 1);
        self.method(s, "matchAll", Regexps::match_all, 1);
        self.method(s, "search", Regexps::search, 1);
        self.method(s, "replace", Regexps::replace, 2);
        self.method(s, "replaceAll", Regexps::replace_all, 2);
        self.method(s, "split", Regexps::split, 2);
        self.quick(s, "split", Strings::quick_split);
    }
}

struct Surrogate;

impl Surrogate {
    const LEAD: u32 = 0xD800;
    const TRAIL: u32 = 0xDC00;
    const END: u32 = 0xE000;
    const ASTRAL: u32 = 0x1_0000;
    const BITS: u32 = 10;

    fn lead(v: u32) -> bool {
        (Self::LEAD..Self::TRAIL).contains(&v)
    }

    fn trail(v: u32) -> bool {
        (Self::TRAIL..Self::END).contains(&v)
    }

    fn join(lead: u32, trail: u32) -> u32 {
        Self::ASTRAL + ((lead - Self::LEAD) << Self::BITS) + (trail - Self::TRAIL)
    }
}
