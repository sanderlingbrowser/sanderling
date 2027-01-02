use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Error, ErrorKind, JsObject, JsString, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, ShapeRef, Slot, SmallStr, Value};

use crate::{Args, Installer};

/// Output past this many bytes holds more than [`j8framework::MAX_STRING_LENGTH`] code units (a code unit takes at most three UTF-8 bytes), so
/// stringify stops there instead of building text it cannot return.
const OUT_MAX: usize = 3 * j8framework::MAX_STRING_LENGTH;

const MAX_GAP: usize = 10;

const SHAPES_CACHED: usize = 8;
/// The largest record layout cached between parse calls.
const SMALL_RECORD: usize = 16;

const PAR_ARRAY: usize = 1 << 14;

const TOJSON_SHAPES: usize = 32;

const TOJSON_PROTOS: usize = 8;

const SHAPES_WRITTEN: usize = 32;

const RESERVE_MAX: usize = 1 << 20;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

const ESCAPE: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 0x20 {
        t[i] = 1;
        i += 1;
    }
    t[b'"' as usize] = 1;
    t[b'\\' as usize] = 1;
    t
};

/// The bytes an ASCII byte takes quoted: two for a short escape (`\n`), six for `\u00XX`.
const fn escaped_len(b: u8) -> usize {
    match b {
        b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

/// The bytes `s` takes quoted, with its quotes.
fn quoted_len(s: &str) -> usize {
    s.bytes().fold(2, |n, b| n + if b.is_ascii() { escaped_len(b) } else { 1 })
}

/// As [`quoted_len`] for code units with lone surrogates, which are written as `\uXXXX`.
fn quoted_units_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).fold(2, |n, c| {
        n + match c {
            Ok(c) => u8::try_from(c).ok().filter(u8::is_ascii).map_or_else(|| c.len_utf8(), escaped_len),
            Err(_) => 6,
        }
    })
}

/// Whether `s` quoted after `len` bytes of output keeps the output within [`OUT_MAX`]. No code unit takes more than six bytes quoted, so a string that fits on
/// that count is not measured: only one long enough to reach the limit is.
fn quote_fits(len: usize, s: &j8framework::JsStr<'_>) -> bool {
    let most = s.utf16_len().saturating_mul(6).saturating_add(2);
    len.saturating_add(most) <= OUT_MAX
        || len.saturating_add(match s.wide().filter(|_| s.lone_surrogates()) {
            Some(units) => quoted_units_len(units),
            None => quoted_len(s.as_str()),
        }) <= OUT_MAX
}

/// As [`quote_fits`] for a property key (no byte of it takes more than six quoted).
fn key_fits(len: usize, key: &str) -> bool {
    len.saturating_add(key.len().saturating_mul(6).saturating_add(2)) <= OUT_MAX || len.saturating_add(quoted_len(key)) <= OUT_MAX
}

/// The fewest code units and the most bytes JSON text for a primitive takes (None for any other value): a string's own units and six bytes for each, one
/// digit and 24 bytes for a number (`-1.2345678901234567e+308`), the literal for the rest.
fn plain_bounds(v: Value<'_>) -> Option<(usize, usize)> {
    Some(match v.kind() {
        ValueKind::Number(x) if x.is_finite() => (1, 24),
        ValueKind::String(s) => (s.utf16_len().saturating_add(2), s.utf16_len().saturating_mul(6).saturating_add(2)),
        ValueKind::Bool(false) => (5, 5),
        ValueKind::Bool(_) | ValueKind::Number(_) | ValueKind::Null | ValueKind::Undefined => (4, 4),
        _ => return None,
    })
}

#[inline]
fn has_zero_byte(word: u64) -> bool {
    word.wrapping_sub(0x0101_0101_0101_0101) & !word & 0x8080_8080_8080_8080 != 0
}

#[inline]
fn unescaped_prefix(bytes: &[u8]) -> usize {
    let special = |&b: &u8| ESCAPE[usize::from(b)] != 0;
    let initial = bytes.len().min(8);
    if let Some(at) = bytes[..initial].iter().position(special) {
        return at;
    }
    if bytes.len() == initial {
        return initial;
    }
    initial + unescaped_words(&bytes[initial..])
}

#[inline(never)]
fn unescaped_words(bytes: &[u8]) -> usize {
    let special = |&b: &u8| ESCAPE[usize::from(b)] != 0;
    let (words, tail) = bytes.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let word = u64::from_ne_bytes(*word);
        if has_zero_byte(word & u64::from_ne_bytes([0xe0; 8])) || has_zero_byte(word ^ u64::from_ne_bytes([b'"'; 8])) || has_zero_byte(word ^ u64::from_ne_bytes([b'\\'; 8])) {
            let start = i * 8;
            return start + bytes[start..start + 8].iter().position(special).expect("a special byte in this word");
        }
    }
    bytes.len() - tail.len() + tail.iter().position(special).unwrap_or(tail.len())
}

/// How long a text is that [`Parser::word`] keeps, for how many there is room, and from what length of the whole text on it is worth the room.
const WORD_LENGTH: usize = 32;
const WORDS_KEPT: usize = 256;
const WORDS_FROM: usize = 1 << 12;

struct Parser<'s, 'a, 'scope, 'x> {
    a: &'a mut Scope<'scope, 'x>,
    text: &'s str,
    pos: usize,
    /// The shapes of the objects read so far, and whether their names are in JSON as they are.
    shapes: Vec<(ShapeRef<'scope>, bool)>,
    /// The one of the last object.
    expected: Option<(ShapeRef<'scope>, bool)>,
    /// One buffer per parse, shared with nested records whenever the outer object does not need it.
    small_record: Option<&'a mut [Value<'scope>; SMALL_RECORD]>,
    spare_pairs: Vec<Vec<(Cow<'s, str>, Value<'scope>)>>,
    spare_items: Vec<Vec<Value<'scope>>>,
    scratch: String,
    /// Short texts made before. Rows of a table repeat the same few, and one that is used as a key again is known by its address.
    words: Vec<Option<JsString<'scope>>>,
    /// Whether the last text read had a surrogate without its other half.
    lone: bool,
}

/// What a value was made from, for a reviver.
enum Source<'s, 'scope> {
    Primitive(Value<'scope>, &'s str),
    Array(Value<'scope>, Vec<Self>),
    Object(Value<'scope>, BTreeMap<Cow<'s, str>, Self>),
}

impl<'s, 'scope> Source<'s, 'scope> {
    fn value(&self) -> Value<'scope> {
        match self {
            Self::Primitive(v, _) | Self::Array(v, _) | Self::Object(v, _) => *v,
        }
    }

    fn part(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Primitive(..) => None,
            Self::Array(_, parts) => parts.get(key.parse::<usize>().ok()?),
            Self::Object(_, parts) => parts.get(key),
        }
    }
}

impl<'s, 'scope> Parser<'s, '_, 'scope, '_> {
    /// Reads the text of `v`, which was read before without an error, once more.
    fn source(&mut self, v: Value<'scope>) -> Result<Source<'s, 'scope>, Error> {
        self.a.check_stack()?;
        self.skip_ws();
        let source = match self.peek() {
            Some(b'{') => {
                let mut parts = BTreeMap::new();
                loop {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        break;
                    }
                    let key = self.string()?;
                    self.skip_ws();
                    self.pos += 1;
                    let part = v.as_object().and_then(|o| o.own(self.a.mc, &key)).unwrap_or_default();
                    let part = self.source(part)?;
                    parts.insert(key, part);
                    if self.peek() == Some(b'}') {
                        break;
                    }
                }
                self.pos += 1;
                Source::Object(v, parts)
            }
            Some(b'[') => {
                let mut parts = Vec::new();
                loop {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        break;
                    }
                    let part = v.as_object().and_then(|o| o.elements().get(parts.len())).unwrap_or_default();
                    parts.push(self.source(part)?);
                    if self.peek() == Some(b']') {
                        break;
                    }
                }
                self.pos += 1;
                Source::Array(v, parts)
            }
            _ => {
                let start = self.pos;
                let text: &'s str = self.text;
                self.value()?;
                Source::Primitive(v, text[start..self.pos].trim_end_matches([' ', '\t', '\n', '\r']))
            }
        };
        self.skip_ws();
        Ok(source)
    }

    fn error(&self, what: &str) -> Error {
        let found = self.text[self.pos..].chars().next().map_or_else(|| String::from("end of JSON input"), |c| alloc::format!("token '{c}'"));
        self.a.throw(ErrorKind::Syntax, &alloc::format!("Unexpected {found} in JSON at position {} ({what})", self.pos))
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.text.as_bytes().get(self.pos) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, lit: &[u8]) -> bool {
        if self.text.as_bytes()[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, b: u8, what: &str) -> Result<(), Error> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(what))
        }
    }

    fn value(&mut self) -> Result<Value<'scope>, Error> {
        self.skip_ws();
        let v = match self.peek() {
            Some(b'{') => self.object()?,
            Some(b'[') => self.array()?,
            Some(b'"') => self.string_value()?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            Some(b't') if self.eat(b"true") => true.into(),
            Some(b'f') if self.eat(b"false") => false.into(),
            Some(b'n') if self.eat(b"null") => Value::Null,
            _ => return Err(self.error("expected a value")),
        };
        self.skip_ws();
        Ok(v)
    }

    fn object(&mut self) -> Result<Value<'scope>, Error> {
        self.a.check_stack()?;
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(self.a.object().into());
        }
        let mut pairs = self.spare_pairs.pop().unwrap_or_default();
        pairs.clear();
        if let Some(o) = self.expected_object(&mut pairs)? {
            if pairs.capacity() != 0 {
                self.spare_pairs.push(pairs);
            }
            return Ok(o.into());
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected a property name"));
            }
            let k = self.string()?;
            self.skip_ws();
            self.expect(b':', "expected ':'")?;
            let v = self.value()?;
            pairs.push((k, v));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    let o = self.build(&pairs);
                    pairs.clear();
                    self.spare_pairs.push(pairs);
                    return Ok(o.into());
                }
                _ => return Err(self.error("expected ',' or '}'")),
            }
        }
    }

    /// Reads an object with the same names in the same order as the last one, as the rows of a table have them: they are only compared, and nothing else has
    /// to be done for them. None if the next name is another one, and what came before it is in `pairs`.
    fn expected_object(&mut self, pairs: &mut Vec<(Cow<'s, str>, Value<'scope>)>) -> Result<Option<JsObject<'scope>>, Error> {
        let Some((shape, true)) = self.expected.or_else(|| self.a.context.plain_json_shape.get().map(|shape| (shape, true))) else { return Ok(None) };
        let n = shape.len();
        if n == 0 || !self.take_name(shape.key(0)) {
            return Ok(None);
        }
        let mut small = self.small_record.take_if(|_| n <= SMALL_RECORD);
        let mut heap = if small.is_none() { self.spare_items.pop().unwrap_or_default() } else { Vec::new() };
        heap.clear();
        let mut count = 0;
        let ended = loop {
            self.skip_ws();
            self.expect(b':', "expected ':'")?;
            let value = self.value()?;
            if let Some(buf) = small.as_deref_mut() {
                buf[count] = value;
            } else {
                heap.push(value);
            }
            count += 1;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => break true,
                _ => return Err(self.error("expected ',' or '}'")),
            }
            self.skip_ws();
            if count == n || !self.take_name(shape.key(count)) {
                break false;
            }
        };
        let items = small.as_deref().map_or(heap.as_slice(), |buf| &buf[..count]);
        let o = if ended && count == n {
            let o = self.a.object_with(n);
            o.fill(self.a.mc, shape, items.iter().map(|&v| Slot::Data(v)));
            self.expected = Some((shape, true));
            Some(o)
        } else {
            pairs.extend(items.iter().enumerate().map(|(i, &v)| (Cow::Owned(String::from(shape.key(i))), v)));
            ended.then(|| self.build(pairs))
        };
        self.pos += usize::from(ended);
        if let Some(buf) = small {
            self.small_record = Some(buf);
        } else {
            heap.clear();
            self.spare_items.push(heap);
        }
        Ok(o)
    }

    /// Consumes the quoted, unescaped name on a match. A different name stays in place for the usual parser.
    #[inline]
    fn take_name(&mut self, name: &str) -> bool {
        let rest = &self.text.as_bytes()[self.pos..];
        let n = name.len();
        if rest.len() > n + 1 && rest[0] == b'"' && rest[n + 1] == b'"' && rest[1..=n] == *name.as_bytes() {
            self.pos += n + 2;
            return true;
        }
        false
    }

    fn names_are_plain(shape: &ShapeRef<'scope>) -> bool {
        (0..shape.len()).all(|i| unescaped_prefix(shape.key(i).as_bytes()) == shape.key(i).len())
    }

    fn build(&mut self, pairs: &[(Cow<'s, str>, Value<'scope>)]) -> JsObject<'scope> {
        let n = pairs.len();
        // Shape keys are immutable and ordered. Reuse a layout only after an
        // exact match, including order. Duplicate keys must go through define.
        let matches = |shape: &ShapeRef<'scope>| {
            shape.len() == n && pairs.iter().enumerate().all(|(i, (key, _))| shape.key(i) == key.as_ref())
        };
        let last = &self.a.context.plain_json_shape;
        let hit = if let Some(i) = self.shapes.iter().rposition(|(shape, _)| matches(shape)) {
            let end = self.shapes.len() - 1;
            self.shapes.swap(i, end);
            Some(self.shapes[end])
        } else {
            last.get().filter(matches).map(|shape| (shape, true))
        };
        if let Some((shape, _)) = hit {
            self.expected = hit;
            let o = self.a.object_with(n);
            o.fill(self.a.mc, shape, pairs.iter().map(|&(_, v)| Slot::Data(v)));
            return o;
        }
        let o = self.a.object_with(n);
        for (k, v) in pairs {
            o.define(self.a.mc, k, Property::data(*v));
        }
        if self.shapes.len() < SHAPES_CACHED
            && let Some(shape) = o.get().props().shape().filter(|s| s.len() == n)
        {
            let known = (shape, Self::names_are_plain(&shape));
            self.shapes.push(known);
            self.expected = Some(known);
            // Bound the names kept beyond this parse, even for large user input.
            if known.1 && n <= SMALL_RECORD && pairs.iter().all(|(key, _)| key.len() <= 64) {
                last.set(Some(shape));
            }
        }
        o
    }

    fn array(&mut self) -> Result<Value<'scope>, Error> {
        self.a.check_stack()?;
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(self.a.array_from_slice(&[]).into());
        }
        let mut items = self.spare_items.pop().unwrap_or_default();
        items.clear();
        loop {
            items.push(self.value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    let o = self.a.array_from_slice(&items);
                    items.clear();
                    self.spare_items.push(items);
                    return Ok(o.into());
                }
                _ => return Err(self.error("expected ',' or ']'")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, Error> {
        let digits = self.text.get(self.pos..self.pos + 4).filter(|d| d.bytes().all(|c| c.is_ascii_hexdigit())).ok_or_else(|| self.error("bad \\u escape"))?;
        self.pos += 4;
        u16::from_str_radix(digits, 16).map_err(|_| self.error("bad \\u escape"))
    }

    fn string(&mut self) -> Result<Cow<'s, str>, Error> {
        let start = self.pos + 1;
        let text: &'s str = self.text;
        let end = start + unescaped_prefix(&text.as_bytes()[start..]);
        if text.as_bytes().get(end) == Some(&b'"') {
            self.pos = end + 1;
            return Ok(Cow::Borrowed(&text[start..end]));
        }
        self.pos = end;
        let mut out = String::from(&text[start..end]);
        self.escaped(&mut out)?;
        Ok(Cow::Owned(out))
    }

    /// `text` as a JS string: the one from before if it was among the last short ones.
    #[inline]
    fn word(&mut self, text: &str) -> JsString<'scope> {
        let bytes = text.as_bytes();
        // A small JSON document has no local word table. Use the realm's
        // short ASCII text cache for repeated values across documents.
        if self.words.is_empty() {
            return self.a.name_text(text);
        }
        if bytes.len() > WORD_LENGTH {
            return self.a.string(text);
        }
        let (mut low, mut high) = ([0; 8], [0; 8]);
        let half = bytes.len().min(8);
        low[..half].copy_from_slice(&bytes[..half]);
        high[..half].copy_from_slice(&bytes[bytes.len() - half..]);
        let mixed = (u64::from_le_bytes(low) ^ u64::from_le_bytes(high).rotate_left(29) ^ bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        #[expect(clippy::cast_possible_truncation, reason = "below the number of places")]
        let place = &mut self.words[(mixed >> 32) as usize % WORDS_KEPT];
        match *place {
            Some(known) if known.as_str() == text => known,
            _ => *place.insert(self.a.string(text)),
        }
    }

    /// Like `string`, but makes the JS string directly: escaped text is
    /// decoded into a reused buffer instead of a fresh `String`.
    fn string_value(&mut self) -> Result<Value<'scope>, Error> {
        let start = self.pos + 1;
        let text: &'s str = self.text;
        let end = start + unescaped_prefix(&text.as_bytes()[start..]);
        if text.as_bytes().get(end) == Some(&b'"') {
            self.pos = end + 1;
            return Ok(self.word(&text[start..end]).into());
        }
        self.pos = end;
        let mut out = core::mem::take(&mut self.scratch);
        out.clear();
        out.push_str(&text[start..end]);
        let read = self.escaped(&mut out);
        let v = match core::mem::take(&mut self.lone) && read.is_ok() {
            false => self.a.string(&out),
            true => self.a.string_units(&Self::units(&text[start..self.pos - 1])),
        };
        self.scratch = out;
        read.map(|()| v.into())
    }

    /// Adds what `\u` escapes in a row stand for, noting a surrogate without its other half: `out` cannot hold it.
    fn flush(&mut self, out: &mut String, units: &mut Vec<u16>) {
        for c in char::decode_utf16(units.drain(..)) {
            self.lone |= c.is_err();
            out.push(c.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }

    /// The code units of string text that was read without an error.
    fn units(text: &str) -> Vec<u16> {
        let mut units = Vec::with_capacity(text.len());
        let mut rest = text.chars();
        while let Some(c) = rest.next() {
            units.push(match (c, if c == '\\' { rest.next() } else { None }) {
                (_, Some('b')) => 8,
                (_, Some('f')) => 0xc,
                (_, Some('n')) => 0xa,
                (_, Some('r')) => 0xd,
                (_, Some('t')) => 9,
                (_, Some('u')) => {
                    let (digits, after) = rest.as_str().split_at(4);
                    rest = after.chars();
                    u16::from_str_radix(digits, 16).unwrap_or(0xfffd)
                }
                (_, Some(c)) => u16::try_from(u32::from(c)).unwrap_or(0xfffd),
                (c, None) => {
                    units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
                    continue;
                }
            });
        }
        units
    }

    fn escaped(&mut self, out: &mut String) -> Result<(), Error> {
        let mut units: Vec<u16> = Vec::new();
        loop {
            let b = self.peek().ok_or_else(|| self.error("unterminated string"))?;
            if b != b'\\' && !units.is_empty() {
                self.flush(out, &mut units);
            }
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                0..=0x1f => return Err(self.error("bad control character in string")),
                b'\\' => {
                    self.pos += 1;
                    let e = self.peek().ok_or_else(|| self.error("unterminated string"))?;
                    self.pos += 1;
                    let simple = match e {
                        b'"' => Some('"'),
                        b'\\' => Some('\\'),
                        b'/' => Some('/'),
                        b'b' => Some('\u{8}'),
                        b'f' => Some('\u{c}'),
                        b'n' => Some('\n'),
                        b'r' => Some('\r'),
                        b't' => Some('\t'),
                        b'u' => None,
                        _ => {
                            self.pos -= 1;
                            return Err(self.error("bad escape"));
                        }
                    };
                    match simple {
                        Some(ch) => {
                            if !units.is_empty() {
                                self.flush(out, &mut units);
                            }
                            out.push(ch);
                        }
                        None => units.push(self.hex4()?),
                    }
                }
                _ => {
                    // The run ends at an ASCII special byte, so it ends on a char boundary.
                    let run = unescaped_prefix(&self.text.as_bytes()[self.pos..]);
                    out.push_str(&self.text[self.pos..self.pos + run]);
                    self.pos += run;
                }
            }
        }
    }

    fn number(&mut self) -> Result<Value<'scope>, Error> {
        let start = self.pos;
        let neg = self.peek() == Some(b'-');
        if neg {
            self.pos += 1;
        }
        let digits_at = self.pos;
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while let Some(b'0'..=b'9') = self.peek() {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("bad number")),
        }
        let digits_end = self.pos;
        let mut plain = true;
        if self.peek() == Some(b'.') {
            plain = false;
            self.pos += 1;
            let frac = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err(self.error("bad number"));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            plain = false;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            let exp = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == exp {
                return Err(self.error("bad number"));
            }
        }
        if plain && digits_end - digits_at <= 15 {
            return Ok(int_f64(&self.text.as_bytes()[digits_at..digits_end], neg).into());
        }
        let x: f64 = self.text[start..self.pos].parse().map_err(|_| self.error("bad number"))?;
        Ok(x.into())
    }
}

struct CachedShape<'scope> {
    ptr: usize,
    shape: ShapeRef<'scope>,
    base: usize,
    n: usize,
}

struct Writer<'scope> {
    gap: String,
    indent: String,
    allow: Option<Vec<JsString<'scope>>>,
    replacer: Option<Value<'scope>>,
    stack: j8framework::Visiting<'scope>,
    clean_shapes: Vec<usize>,
    clean_protos: Vec<JsObject<'scope>>,
    quoted: String,
    cached_shapes: Vec<CachedShape<'scope>>,
    cached_at: Vec<usize>,
    cached_len: Vec<usize>,
    plain: Vec<Value<'scope>>,
}

impl<'scope> Writer<'scope> {
    fn quote_string(out: &mut String, s: &j8framework::JsStr<'_>) {
        match s.wide().filter(|_| s.lone_surrogates()) {
            Some(units) => quote_units(out, units),
            None => Self::quote(out, s.as_str()),
        }
    }

    fn quote(out: &mut String, s: &str) {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            out.push_str("\"\"");
            return;
        }
        if bytes.len() == 1 && ESCAPE[usize::from(bytes[0])] == 0 {
            out.push('"');
            out.push(char::from(bytes[0]));
            out.push('"');
            return;
        }
        let n = bytes.len();
        let i = unescaped_prefix(bytes);
        if i == n {
            out.reserve(n + 2);
            out.push('"');
            out.push_str(s);
            out.push('"');
            return;
        }
        quote_from(out, s, i);
    }

    /// Whether `key` is an array index.
    fn numeric(key: &str) -> bool {
        key.as_bytes().first().is_some_and(u8::is_ascii_digit) && key.parse::<u32>().is_ok_and(|i| i != u32::MAX && (i == 0) == key.starts_with('0') && (i != 0 || key.len() == 1))
    }

    /// The keys of an object that is not plain: a proxy, or one whose properties are not all kept in it.
    fn other_keys(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Vec<(SmallStr, Option<usize>)>, Error> {
        let mut keys = Vec::new();
        for k in a.own_property_keys(o)? {
            let PropertyKey::String(s) = k else { continue };
            if a.get_own_property(o, Key::Str(&s))?.is_some_and(|p| p.enumerable) {
                keys.push((SmallStr::from(&**s), None));
            }
        }
        Ok(keys)
    }

    fn keys(o: JsObject<'scope>) -> Vec<(SmallStr, Option<usize>)> {
        let d = o.borrow();
        let mut keys: Vec<(SmallStr, Option<usize>)> = Vec::new();
        if o.is_array() {
            keys.extend((0..o.elements().len()).map(|i| (j8framework::number_text(f64::from(u32::try_from(i).unwrap_or(u32::MAX))), None)));
            keys.extend(o.indices_between_gaps().into_iter().map(|i| (j8framework::number_text(f64::from(i)), None)));
        }
        let props = d.object().props();
        let direct = o.get().is_plain() && !props.is_dict();
        props.each_place(|at, k, attrs| {
            if attrs.enumerable() {
                keys.push((SmallStr::from(k), direct.then_some(at)));
            }
        });
        if keys.iter().any(|(k, _)| Self::numeric(k)) {
            // Array indices come first, in order.
            keys.sort_by_key(|(k, _)| if Self::numeric(k) { k.parse::<u32>().unwrap_or(u32::MAX) } else { u32::MAX });
        }
        keys
    }

    #[cold]
    fn user_code(&mut self) {
        self.clean_shapes.clear();
        self.clean_protos.clear();
    }

    fn owns_to_json(&mut self, o: JsObject<'scope>) -> bool {
        const KEY: &str = "toJSON";
        let props = o.get().props();
        if let Some(ptr) = props.shape_id() {
            if self.clean_shapes.contains(&ptr) {
                return false;
            }
            if props.position(KEY).is_some() {
                return true;
            }
            if self.clean_shapes.len() < TOJSON_SHAPES {
                self.clean_shapes.push(ptr);
            }
            return false;
        }
        props.position(KEY).is_some()
    }

    fn remember_proto(&mut self, o: JsObject<'scope>) {
        if self.clean_protos.len() < TOJSON_PROTOS && !self.clean_protos.iter().any(|&p| j8framework::ScopeLocal::ptr_eq(p, o)) {
            self.clean_protos.push(o);
        }
    }

    fn to_json_absent(&self, v: Value<'scope>) -> bool {
        let Some(o) = v.as_object() else {
            return !matches!(v.kind(), ValueKind::BigInt(_));
        };
        if !o.get().is_plain() {
            return false;
        }
        let props = o.get().props();
        let own_clean = match props.shape_id() {
            Some(ptr) => self.clean_shapes.contains(&ptr),
            None => !props.is_dict(),
        };
        if !own_clean {
            return false;
        }
        match o.get().proto() {
            Some(p) => self.clean_protos.iter().any(|&c| j8framework::ScopeLocal::ptr_eq(c, p)),
            None => true,
        }
    }

    fn resolve_to_json(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        const KEY: &str = "toJSON";
        if self.to_json_absent(v) {
            return Ok(Value::Undefined);
        }
        let Some(mut o) = v.as_object() else {
            self.user_code();
            return a.get_named(v, KEY);
        };
        let mut root = true;
        loop {
            if self.clean_protos.iter().any(|&p| j8framework::ScopeLocal::ptr_eq(p, o)) {
                return Ok(Value::Undefined);
            }
            if !o.get().is_plain() || self.owns_to_json(o) {
                self.user_code();
                return a.get_named(v, KEY);
            }
            let Some(p) = o.get().proto() else {
                if !root {
                    self.remember_proto(o);
                }
                return Ok(Value::Undefined);
            };
            if !root {
                self.remember_proto(o);
            }
            root = false;
            o = p;
        }
    }

    fn property(&mut self, a: &mut Scope<'scope, '_>, holder: Value<'scope>, key: &str, read: Option<Value<'scope>>, out: &mut String) -> Result<bool, Error> {
        let mut v = match read {
            Some(v) => v,
            None => {
                let v = a.get_named(holder, key)?;
                self.user_code();
                v
            }
        };
        if matches!(v.kind(), ValueKind::Object(_) | ValueKind::BigInt(_)) {
            let to_json = self.resolve_to_json(a, v)?;
            if a.is_callable(to_json) {
                let k = a.string(key);
                v = a.call(to_json, v, &[k.into()])?;
                self.user_code();
            }
        }
        if let Some(r) = self.replacer {
            let k = a.string(key);
            v = a.call(r, holder, &[k.into(), v])?;
            self.user_code();
        }
        self.write_value(a, v, out)
    }

    fn write_value(&mut self, a: &mut Scope<'scope, '_>, v: Value<'scope>, out: &mut String) -> Result<bool, Error> {
        match v.kind() {
            ValueKind::Null => out.push_str("null"),
            ValueKind::Number(x) if !x.is_finite() => out.push_str("null"),
            ValueKind::Bool(true) => out.push_str("true"),
            ValueKind::Bool(false) => out.push_str("false"),
            ValueKind::String(s) => Self::write_string(a, out, j8framework::ScopeLocal::get(s))?,
            ValueKind::Number(x) => push_number(out, x),
            ValueKind::BigInt(_) => return Err(a.throw(ErrorKind::Type, "Do not know how to serialize a BigInt")),
            ValueKind::Object(o) if !o.is_callable() => {
                let inner = Json::unwrapped(a, v)?;
                if inner.as_object().is_none() {
                    return self.write_value(a, inner, out);
                }
                if matches!(o.borrow().kind, ObjectKind::RawJson) {
                    let raw = o.own(a.mc, "rawJSON").unwrap_or_default();
                    let raw = a.to_string(raw)?;
                    if raw.len().saturating_add(out.len()) > OUT_MAX {
                        return Err(a.string_too_long());
                    }
                    out.push_str(&raw);
                    return Ok(true);
                }
                a.check_stack()?;
                if !self.stack.enter(o) {
                    return Err(a.throw(ErrorKind::Type, "Converting circular structure to JSON"));
                }
                if a.is_array(o.into())? {
                    self.array(a, o, out)?;
                } else {
                    self.object(a, o, out)?;
                }
                self.stack.leave();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Quote a string value, refusing it before writing when it would take the output past [`OUT_MAX`]. Strings are what makes the output long fast (an
    /// escaped one is up to six times longer); the final string is checked exactly anyway. Kept out of [`Writer::write_value`], whose frame every level of
    /// nesting takes.
    #[inline(never)]
    fn write_string(a: &Scope<'_, '_>, out: &mut String, s: &j8framework::JsStr<'_>) -> Result<(), Error> {
        if !quote_fits(out.len(), s) {
            return Err(a.string_too_long());
        }
        Self::quote_string(out, s);
        Ok(())
    }

    fn newline(&self, out: &mut String) {
        if !self.gap.is_empty() {
            out.push('\n');
            out.push_str(&self.indent);
        }
    }

    fn reserve_rest(out: &mut String, each: usize, rest: usize) {
        if rest == 0 || each == 0 {
            return;
        }
        let step = each.saturating_add(each / 8).saturating_add(1);
        out.reserve(step.saturating_mul(rest).min(RESERVE_MAX));
    }

    fn one(&mut self, a: &mut Scope<'scope, '_>, holder: Value<'scope>, key: &str, read: Option<Value<'scope>>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let mark = out.len();
        if !*first {
            out.push(',');
        }
        self.newline(out);
        if !key_fits(out.len(), key) {
            return Err(a.string_too_long());
        }
        Self::quote(out, key);
        out.push(':');
        if !self.gap.is_empty() {
            out.push(' ');
        }
        if self.property(a, holder, key, read, out)? {
            *first = false;
        } else {
            out.truncate(mark);
        }
        Ok(())
    }

    fn object_allow(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let keys = self.allow.clone().unwrap_or_default();
        for k in keys {
            let text = j8framework::SmallStr::from(k.as_str());
            self.one(a, o.into(), &text, None, out, first)?;
        }
        Ok(())
    }

    /// Whether `o` is the `arguments` of a sloppy function that has the values of some in its variables.
    fn is_mapped(o: JsObject<'scope>) -> bool {
        o.get().props().shape().is_some_and(|shape| shape.digit_keys()) && matches!(o.borrow().kind, ObjectKind::Arguments(Some(_)))
    }

    fn object_keys(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let keys = if o.get().is_plain() || o.is_array() { Self::keys(o) } else { Self::other_keys(a, o)? };
        let shape = o.get().props().shape_id();
        let mapped = Self::is_mapped(o);
        for (k, at) in keys {
            let read = at.filter(|_| !mapped && shape.is_some() && o.get().props().shape_id() == shape).and_then(|i| o.get().props().read_data(i));
            self.one(a, o.into(), &k, read, out, first)?;
        }
        Ok(())
    }

    fn object_cached(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let ptr = o.get().props().shape_id().expect("shaped object");
        if let Some(hit) = self.cached_shapes.iter().position(|c| c.ptr == ptr) {
            return self.write_cached(a, o, hit, out, first);
        }
        if self.cached_shapes.len() >= SHAPES_WRITTEN {
            return self.object_keys(a, o, out, first);
        }
        let shape = o.get().props().shape().expect("shape pointer is live");
        let n = shape.len();
        if (0..n).any(|i| Self::numeric(shape.key(i))) {
            return self.object_keys(a, o, out, first);
        }
        let base = self.cached_at.len();
        for i in 0..n {
            if !shape.attrs(i).enumerable() {
                self.cached_at.push(usize::MAX);
                self.cached_len.push(0);
                continue;
            }
            let start = self.quoted.len();
            if !key_fits(start, shape.key(i)) {
                return Err(a.string_too_long());
            }
            Self::quote(&mut self.quoted, shape.key(i));
            self.cached_at.push(start);
            self.cached_len.push(self.quoted.len() - start);
        }
        self.cached_shapes.push(CachedShape { ptr: shape.id(), shape, base, n });
        self.write_cached(a, o, self.cached_shapes.len() - 1, out, first)
    }

    fn write_cached(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, hit: usize, out: &mut String, first: &mut bool) -> Result<(), Error> {
        let (base, n, ptr) = {
            let c = &self.cached_shapes[hit];
            (c.base, c.n, c.ptr)
        };
        for i in 0..n {
            let start = self.cached_at[base + i];
            if start == usize::MAX {
                continue;
            }
            let len = self.cached_len[base + i];
            if out.len().saturating_add(len) > OUT_MAX {
                return Err(a.string_too_long());
            }
            let mark = out.len();
            if !*first {
                out.push(',');
            }
            self.newline(out);
            out.push_str(&self.quoted[start..start + len]);
            out.push(':');
            if !self.gap.is_empty() {
                out.push(' ');
            }
            let read = if o.get().props().shape_id() == Some(ptr) { o.get().props().read_data(i) } else { None };
            let wrote = match read {
                Some(v) if self.replacer.is_none() && self.to_json_absent(v) => self.write_value(a, v, out)?,
                _ => {
                    let key = SmallStr::from(self.cached_shapes[hit].shape.key(i));
                    self.property(a, o.into(), &key, read, out)?
                }
            };
            if wrote {
                *first = false;
            } else {
                out.truncate(mark);
            }
        }
        Ok(())
    }

    fn object(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<(), Error> {
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        out.push('{');
        let mut first = true;
        if self.allow.is_some() {
            self.object_allow(a, o, out, &mut first)?;
        } else if self.replacer.is_none() && !o.is_array() && o.get().is_plain() && !o.get().props().is_dict() && o.get().props().shape_id().is_some() && !Self::is_mapped(o) {
            self.object_cached(a, o, out, &mut first)?;
        } else {
            self.object_keys(a, o, out, &mut first)?;
        }
        if !self.gap.is_empty() {
            self.indent = outer;
        }
        if !first {
            self.newline(out);
        }
        out.push('}');
        Ok(())
    }

    fn dense_len(o: JsObject<'scope>) -> Option<u32> {
        if !o.is_array() {
            return None;
        }
        let len = o.array_length()?;
        (len as usize == o.elements().len()).then_some(len)
    }

    fn element_at(o: JsObject<'scope>, i: u32, len: u32) -> Option<Value<'scope>> {
        let n = o.elements().len();
        if o.array_length() != Some(len) || len as usize != n || i as usize >= n {
            return None;
        }
        o.elements().get(i as usize)
    }

    /// Writes a dense array of primitives (false for any other array). Text that cannot be a string is refused before it is written: one pass counts the
    /// fewest code units and the most bytes the elements take, and only output whose most may pass [`OUT_MAX`] is checked element by element.
    fn plain_array(&mut self, a: &Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<bool, Error> {
        if self.replacer.is_some() || !self.gap.is_empty() || !o.is_array() {
            return Ok(false);
        }
        let Some(len) = Self::dense_len(o) else {
            return Ok(false);
        };
        let n = len as usize;
        if n == 0 {
            out.push_str("[]");
            return Ok(true);
        }
        if o.elements().get(0).and_then(plain_bounds).is_none() {
            return Ok(false);
        }
        let mut items = core::mem::take(&mut self.plain);
        o.elements().extend_into(&mut items);
        let written = Self::plain_items(a, &items, out);
        items.clear();
        self.plain = items;
        written
    }

    /// [`Writer::plain_array`] for the elements, copied once into the writer's reused buffer.
    fn plain_items(a: &Scope<'scope, '_>, items: &[Value<'scope>], out: &mut String) -> Result<bool, Error> {
        let n = items.len();
        let (mut least, mut most) = (n + 1, n + 1);
        for &v in items {
            let Some((l, m)) = plain_bounds(v) else {
                return Ok(false);
            };
            least = least.saturating_add(l);
            most = most.saturating_add(m);
        }
        if least > j8framework::MAX_STRING_LENGTH {
            return Err(a.string_too_long());
        }
        let fits = out.len().saturating_add(most) <= OUT_MAX;
        if fits && n >= PAR_ARRAY {
            Self::parallel_plain(a, items, out);
            return Ok(true);
        }
        out.push('[');
        for (i, &v) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if !fits && !Self::plain_fits(out.len(), v) {
                return Err(a.string_too_long());
            }
            Self::push_plain(out, v);
        }
        out.push(']');
        Ok(true)
    }

    /// Whether a primitive written after `len` bytes of output keeps it within [`OUT_MAX`].
    fn plain_fits(len: usize, v: Value<'_>) -> bool {
        match v.kind() {
            ValueKind::String(s) => quote_fits(len, j8framework::ScopeLocal::get(s)),
            _ => len.saturating_add(24) <= OUT_MAX,
        }
    }

    /// Writes a long dense array of primitives in chunks on the pool's threads. Only for elements whose most bytes fit [`OUT_MAX`]: no chunk then builds
    /// more than its share of that.
    fn parallel_plain(a: &Scope<'scope, '_>, items: &[Value<'scope>], out: &mut String) {
        #[derive(Clone, Copy)]
        enum Part<'s> {
            Number(f64),
            Text(&'s str),
            Raw(&'static str),
        }
        let parts: Vec<Part<'_>> = items
            .iter()
            .map(|v| match v.kind() {
                ValueKind::Number(x) if x.is_finite() => Part::Number(x),
                ValueKind::String(s) => Part::Text(j8framework::ScopeLocal::get(s).as_str()),
                ValueKind::Bool(true) => Part::Raw("true"),
                ValueKind::Bool(false) => Part::Raw("false"),
                _ => Part::Raw("null"),
            })
            .collect();
        let pieces = a.par().chunks(&parts, &|chunk: &[Part<'_>]| {
            let mut s = String::new();
            for (i, p) in chunk.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                match *p {
                    Part::Number(x) => push_number(&mut s, x),
                    Part::Text(t) => Writer::quote(&mut s, t),
                    Part::Raw(r) => s.push_str(r),
                }
            }
            s
        });
        let bytes = pieces.iter().map(String::len).sum::<usize>() + pieces.len() + 1;
        out.reserve(bytes);
        out.push('[');
        for (i, p) in pieces.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(p);
        }
        out.push(']');
    }

    fn array(&mut self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, out: &mut String) -> Result<(), Error> {
        if self.plain_array(a, o, out)? {
            return Ok(());
        }
        let outer = if self.gap.is_empty() { String::new() } else { self.indent.clone() };
        if !self.gap.is_empty() {
            self.indent.push_str(&self.gap);
        }
        let dense = Self::dense_len(o);
        let len = if let Some(n) = dense {
            n
        } else {
            let n = a.get_named(o.into(), "length")?;
            a.to_uint32(n)?
        };
        out.push('[');
        for i in 0..len {
            let before = out.len();
            if i > 0 {
                out.push(',');
            }
            self.newline(out);
            let mut buf = [0u8; 10];
            let key = fmt_index(i, &mut buf);
            let read = dense.and_then(|n| Self::element_at(o, i, n));
            if !self.property(a, o.into(), key, read, out)? {
                out.push_str("null");
            }
            if out.len() > OUT_MAX {
                return Err(a.string_too_long());
            }
            if i == 0 && len > 1 {
                Self::reserve_rest(out, out.len().saturating_sub(before), (len - 1) as usize);
            }
        }
        if !self.gap.is_empty() {
            self.indent = outer;
        }
        if len > 0 {
            self.newline(out);
        }
        out.push(']');
        Ok(())
    }
}

struct Json;

impl Json {
    /// What an object made by `new Number`, `new String`, `new Boolean` or `Object(1n)` stands for; anything else as it is.
    fn unwrapped<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let Some(o) = v.as_object() else { return Ok(v) };
        let ObjectKind::Primitive(inner) = o.borrow().kind else { return Ok(v) };
        Ok(match inner.kind() {
            ValueKind::Number(_) => a.to_number(v)?.into(),
            ValueKind::String(_) => a.to_string(v)?.into(),
            ValueKind::Bool(_) | ValueKind::BigInt(_) => inner,
            _ => v,
        })
    }

    fn parse<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        a.work(text.len() / 4)?;
        let words = if text.len() < WORDS_FROM { Vec::new() } else { alloc::vec![None; WORDS_KEPT] };
        let mut record = [Value::Undefined; SMALL_RECORD];
        let mut p = Parser { a, text: &text, pos: 0, shapes: Vec::new(), expected: None, small_record: Some(&mut record), spare_pairs: Vec::new(), spare_items: Vec::new(), scratch: String::new(), words, lone: false };
        let v = p.value()?;
        if p.pos != text.len() {
            return Err(p.error("unexpected trailing input"));
        }
        let reviver = args.at(1);
        if !a.is_callable(reviver) {
            return Ok(v);
        }
        // Most functions do not look at what a value was made from.
        let looks = !a.invoke.ignores_after(a, reviver, 2);
        if !looks {
            let root = a.object();
            root.set(a.mc, "", v);
            let key = a.string("");
            return Self::revive(a, root.into(), key, reviver, None, false);
        }
        a.work(text.len() / 4)?;
        let mut p = Parser { a, text: &text, pos: 0, shapes: Vec::new(), expected: None, small_record: None, spare_pairs: Vec::new(), spare_items: Vec::new(), scratch: String::new(), words: Vec::new(), lone: false };
        let source = p.source(v)?;
        let root = a.object();
        root.set(a.mc, "", v);
        let key = a.string("");
        Self::revive(a, root.into(), key, reviver, Some(&source), true)
    }

    /// `looks` is false if the reviver does not see its third argument.
    fn revive<'scope>(a: &mut Scope<'scope, '_>, holder: Value<'scope>, key: JsString<'scope>, reviver: Value<'scope>, source: Option<&Source<'_, 'scope>>, looks: bool) -> Result<Value<'scope>, Error> {
        a.check_stack()?;
        let v = a.get_named(holder, &key)?;
        // It says nothing any more about a value that the reviver changed.
        let source = source.filter(|s| s.value().same_value(v));
        let mut about = Value::Undefined;
        if looks {
            let o = a.object();
            if let Some(Source::Primitive(_, text)) = source {
                let text = a.string(text);
                o.set(a.mc, "source", text.into());
            }
            about = o.into();
        }
        if let Some(o) = v.as_object() {
            if a.is_array(v)? {
                // Whatever length it says it has: it may be a proxy, or the reviver have changed it.
                let len = a.length_of_array_like(v)?;
                let mut i = 0.0;
                while i < len {
                    a.work(1)?;
                    Self::revive_part(a, o, &alloc::format!("{i}"), reviver, source, looks)?;
                    i += 1.0;
                }
                return a.call(reviver, holder, &[key.into(), v, about][..2 + usize::from(looks)]);
            }
            let keys: Vec<SmallStr> = if o.get().is_plain() {
                Writer::keys(o).into_iter().map(|(k, _)| k).collect()
            } else {
                Writer::other_keys(a, o)?.into_iter().map(|(k, _)| k).collect()
            };
            for k in keys {
                Self::revive_part(a, o, &k, reviver, source, looks)?;
            }
        }
        a.call(reviver, holder, &[key.into(), v, about][..2 + usize::from(looks)])
    }

    fn revive_part<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, k: &str, reviver: Value<'scope>, source: Option<&Source<'_, 'scope>>, looks: bool) -> Result<(), Error> {
        let part = source.and_then(|s| s.part(k));
        let k = a.string(k);
        let nv = Self::revive(a, o.into(), k, reviver, part, looks)?;
        if nv == Value::Undefined {
            a.delete_property(o, j8framework::Key::Str(&k))?;
        } else {
            a.create_data_property(o, j8framework::Key::Str(&k), nv)?;
        }
        Ok(())
    }

    fn raw_json<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        let space = |b: Option<&u8>| matches!(b, None | Some(b' ' | b'\t' | b'\n' | b'\r'));
        let bytes = text.as_bytes();
        if space(bytes.first()) || space(bytes.last()) || matches!(bytes.first(), Some(b'{' | b'[')) {
            return Err(a.throw(ErrorKind::Syntax, "the text for JSON.rawJSON must be that of a primitive value, without space around it"));
        }
        let mut p = Parser { a, text: &text, pos: 0, shapes: Vec::new(), expected: None, small_record: None, spare_pairs: Vec::new(), spare_items: Vec::new(), scratch: String::new(), words: Vec::new(), lone: false };
        p.value()?;
        if p.pos != text.len() {
            return Err(p.error("unexpected trailing input"));
        }
        let o = ObjectData { kind: ObjectKind::RawJson, proto: None, ..ObjectData::default() }.alloc(a.mc);
        o.set(a.mc, "rawJSON", text.into());
        a.set_integrity_level(o, j8framework::Integrity::Frozen)?;
        Ok(o.into())
    }

    fn is_raw_json<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(args.at(0).as_object().is_some_and(|o| matches!(o.borrow().kind, ObjectKind::RawJson)).into())
    }

    fn stringify<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (replacer, allow) = match args.at(1).kind() {
            f if a.is_callable(Value::from(f)) => (Some(Value::from(f)), None),
            ValueKind::Object(o) if a.is_array(o.into())? => {
                let len = a.length_of_array_like(o.into())?;
                let mut keys: Vec<JsString<'scope>> = Vec::new();
                let mut at = 0.0;
                while at < len {
                    let item = a.get_index(o.into(), at)?;
                    at += 1.0;
                    let k = match item.kind() {
                        ValueKind::String(s) => Some(s),
                        ValueKind::Number(_) => Some(a.to_string(item)?),
                        ValueKind::Object(o) if matches!(o.borrow().kind, ObjectKind::Primitive(v) if matches!(v.kind(), ValueKind::String(_) | ValueKind::Number(_))) => Some(a.to_string(item)?),
                        _ => None,
                    };
                    if let Some(k) = k
                        && !keys.iter().any(|e| ***e == **k)
                    {
                        keys.push(k);
                    }
                }
                (None, Some(keys))
            }
            _ => (None, None),
        };
        let gap = match Self::unwrapped(a, args.at(2))?.kind() {
            ValueKind::Number(n) => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, MAX_GAP]")]
                let n = libm::trunc(n.clamp(0.0, 10.0)) as usize;
                " ".repeat(n.min(MAX_GAP))
            }
            ValueKind::String(s) => s.chars().take(MAX_GAP).collect(),
            _ => String::new(),
        };
        let mut w = Writer {
            gap,
            indent: String::new(),
            allow,
            replacer,
            stack: j8framework::Visiting::default(),
            clean_shapes: Vec::new(),
            clean_protos: Vec::new(),
            quoted: String::new(),
            cached_shapes: Vec::new(),
            cached_at: Vec::new(),
            cached_len: Vec::new(),
            plain: Vec::new(),
        };
        // Only a replacer sees the object that has the value.
        let holder = replacer.map_or(Value::Undefined, |_| {
            let wrapper = ObjectData { proto: Some(a.context.object_proto), ..ObjectData::default() }.alloc(a.mc);
            wrapper.set(a.mc, "", args.at(0));
            wrapper.into()
        });
        let mut out = String::new();
        if w.property(a, holder, "", Some(args.at(0)), &mut out)? { Ok(a.try_string(&out)?.into()) } else { Ok(Value::Undefined) }
    }
}

impl Installer<'_, '_> {
    pub(crate) fn json(&mut self) {
        let j = self.plain();
        self.method(j, "parse", Json::parse, 2);
        self.context.json_parse.set(self.mc, j.own(self.mc, "parse").and_then(|f| f.as_object()));
        self.method(j, "stringify", Json::stringify, 3);
        self.method(j, "rawJSON", Json::raw_json, 1);
        self.method(j, "isRawJSON", Json::is_raw_json, 1);
        self.set(self.context.global, "JSON", j.into());
    }
}

impl Writer<'_> {
    fn push_plain(out: &mut String, v: Value<'_>) {
        match v.kind() {
            ValueKind::Number(x) if x.is_finite() => push_number(out, x),
            ValueKind::String(s) => Self::quote_string(out, j8framework::ScopeLocal::get(s)),
            ValueKind::Bool(true) => out.push_str("true"),
            ValueKind::Bool(false) => out.push_str("false"),
            _ => out.push_str("null"),
        }
    }
}

#[inline]
fn push_number(out: &mut String, x: f64) {
    #[expect(clippy::cast_possible_truncation, reason = "the comparison below confirms it is a safe integer")]
    let i = x as i64;
    #[expect(clippy::cast_precision_loss, reason = "exact within the safe integer range")]
    if x.abs() <= MAX_SAFE_INTEGER && i as f64 == x {
        push_int(out, i);
        return;
    }
    let mut buf = ryu_js::Buffer::new();
    out.push_str(buf.format(x));
}

fn push_int(out: &mut String, i: i64) {
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    let mut n = i.unsigned_abs();
    loop {
        at -= 1;
        let digit = (n % 10) as u8;
        buf[at] = b'0' + digit;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if i < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    out.push_str(core::str::from_utf8(&buf[at..]).expect("digits are ascii"));
}

fn fmt_index(i: u32, buf: &mut [u8; 10]) -> &str {
    let mut n = i;
    let mut at = buf.len();
    loop {
        at -= 1;
        let digit = (n % 10) as u8;
        buf[at] = b'0' + digit;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    core::str::from_utf8(&buf[at..]).expect("digits are ascii")
}

fn int_f64(digits: &[u8], neg: bool) -> f64 {
    let mut n = 0u64;
    for &d in digits {
        n = n * 10 + (u64::from(d) - u64::from(b'0'));
    }
    #[expect(clippy::cast_precision_loss, reason = "at most 15 digits, exact in f64")]
    let x = n as f64;
    if neg { -x } else { x }
}

fn quote_from(out: &mut String, s: &str, mut i: usize) {
    let bytes = s.as_bytes();
    out.reserve(s.len().saturating_mul(2).saturating_add(2));
    out.push('"');
    let mut from = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if ESCAPE[usize::from(b)] == 0 {
            i += 1;
            continue;
        }
        out.push_str(&s[from..i]);
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            _ => push_u00(out, b),
        }
        i += 1;
        from = i;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

fn quote_units(out: &mut String, units: &[u16]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for c in char::decode_utf16(units.iter().copied()) {
        match c {
            Ok('"') => out.push_str("\\\""),
            Ok('\\') => out.push_str("\\\\"),
            Ok('\u{8}') => out.push_str("\\b"),
            Ok('\u{c}') => out.push_str("\\f"),
            Ok('\n') => out.push_str("\\n"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\t') => out.push_str("\\t"),
            Ok(c) if u32::from(c) < 0x20 => push_u00(out, u8::try_from(c).unwrap_or_default()),
            Ok(c) => out.push(c),
            Err(e) => {
                let u = e.unpaired_surrogate();
                out.push_str("\\u");
                for shift in [12, 8, 4, 0] {
                    out.push(char::from(HEX[usize::from(u >> shift & 0xf)]));
                }
            }
        }
    }
    out.push('"');
}

fn push_u00(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\u00");
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 0x0f)]));
}

#[cfg(test)]
mod tests {
    use super::{ESCAPE, unescaped_prefix};

    #[test]
    fn word_scan_matches_byte_scan_across_boundaries() {
        for len in [0, 1, 7, 8, 9, 15, 16, 17, 23, 24, 25, 64] {
            let mut bytes = vec![b'a'; len];
            assert_eq!(unescaped_prefix(&bytes), len);
            for at in 0..len {
                for byte in 0..=u8::MAX {
                    bytes[at] = byte;
                    let expected = if ESCAPE[usize::from(byte)] == 0 { len } else { at };
                    assert_eq!(unescaped_prefix(&bytes), expected);
                }
                bytes[at] = b'a';
            }
        }
    }
}
