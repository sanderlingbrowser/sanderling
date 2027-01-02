use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Error, ErrorKind, JsStr, JsString, Scope, Units, Value};
use memchr::memmem;

use crate::charged::{Charged, Refused};
use crate::{Args, Installer};

#[expect(clippy::cast_precision_loss, reason = "2^29 - 24 is exact in an f64")]
const MAX_STRING_LENGTH: f64 = j8framework::MAX_STRING_LENGTH as f64;

// haystacks shorter than this (in bytes) are searched without building a memmem::Finder
const SHORT: usize = 64;

pub(crate) struct Strings;

/// The native `$f` as a [`j8framework::QuickFn`]: with a string and values that are none of a script's objects it runs no script.
macro_rules! quick_text {
    ($f:expr) => {
        |a, this, args| {
            let plain = |v: &Value<'_>| matches!(v.kind(), ValueKind::String(_) | ValueKind::Number(_) | ValueKind::Undefined);
            if this.as_string().is_none() || !args.iter().all(plain) {
                return None;
            }
            $f(a, this, args).ok()
        }
    };
}
pub(crate) use quick_text;

/// As [`quick_text`], where `$short` says what the native gives for two short texts of ASCII only, without a word about where to begin.
macro_rules! quick_search {
    ($f:expr, $short:expr) => {
        |a, this, args| {
            if let [n] = args
                && let (Some(s), Some(n)) = (this.as_string(), n.as_string())
                && s.byte_len() <= SHORT
                && s.unit_ascii()
                && n.unit_ascii()
            {
                return Some($short(a, &**s, &**n));
            }
            let usual: j8framework::QuickFn = quick_text!($f);
            usual(a, this, args)
        }
    };
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

impl Strings {
    fn this<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>) -> Result<JsString<'scope>, Error> {
        if this.is_nullish() {
            return Err(a.throw(ErrorKind::Type, "String.prototype method called on null or undefined"));
        }
        a.to_string(this)
    }

    pub(crate) fn cut<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, r: core::ops::Range<usize>) -> JsString<'scope> {
        match s.units() {
            Units::Ascii(b) => {
                let end = r.end.min(b.len());
                a.piece(s, &s[r.start.min(end)..end])
            }
            Units::Wide(_) => a.slice_units(s, r),
        }
    }

    fn from_units<'scope>(a: &Scope<'scope, '_>, u: &[u16]) -> Value<'scope> {
        a.string_units(u).into()
    }

    fn count<'scope>(n: usize) -> Value<'scope> {
        Value::Number(f64::from(u32::try_from(n).unwrap_or(u32::MAX)))
    }

    /// The place that `v` says, if that is not before the start.
    fn position<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Option<usize>, Error> {
        let i = a.to_integer_or_infinity(v)?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "past the end is past the end")]
        Ok((i >= 0.0).then_some(i as usize))
    }

    fn clamp<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, len: usize, default: usize) -> Result<usize, Error> {
        if v == Value::Undefined {
            return Ok(default);
        }
        let x = a.to_integer_or_infinity(v)?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, len]")]
        let r = if x <= 0.0 { 0 } else { (x.min(f64::from(u32::try_from(len).unwrap_or(u32::MAX)))) as usize };
        Ok(r)
    }

    fn relative<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, len: usize, default: usize) -> Result<usize, Error> {
        if v == Value::Undefined {
            return Ok(default);
        }
        let x = a.to_integer_or_infinity(v)?;
        let len_f = f64::from(u32::try_from(len).unwrap_or(u32::MAX));
        let r = if x < 0.0 { len_f + x } else { x.min(len_f) };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, len]")]
        let r = if r < 0.0 { 0 } else { r as usize };
        Ok(r)
    }

    /// The code units `s` takes case-mapped, counted without mapping it (a code point maps to three at most, and Σ to a final ς or σ alike).
    fn mapped_units(s: JsString<'_>, upper: bool) -> usize {
        char::decode_utf16(s.encode_utf16())
            .map(|c| match c {
                Ok(c) if Self::has_newer_case(c) => c.len_utf16(),
                Ok(c) if upper => c.to_uppercase().map(char::len_utf16).sum(),
                Ok(c) => c.to_lowercase().map(char::len_utf16).sum(),
                Err(_) => 1,
            })
            .sum()
    }

    /// Whether `s` has only ASCII characters that stay as they are, in every language: the names that programs map mostly do.
    pub(crate) fn has_case(s: &str, upper: bool) -> bool {
        s.bytes().all(|b| b.is_ascii() && !if upper { b.is_ascii_lowercase() } else { b.is_ascii_uppercase() })
    }

    /// `s` case-mapped. A mapping can take a string three times longer, so a string that long is measured first and refused before it is mapped.
    pub(crate) fn case<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, upper: bool) -> Result<Value<'scope>, Error> {
        if Self::has_case(&s, upper) {
            return Ok(s.into());
        }
        // A short one is mapped in place, without a detour.
        let mut few = [0; SHORT];
        if let Some(to) = few.get_mut(..s.len())
            && s.is_ascii()
        {
            to.copy_from_slice(s.as_bytes());
            if upper { to.make_ascii_uppercase() } else { to.make_ascii_lowercase() }
            if let Ok(mapped) = core::str::from_utf8(to) {
                return Ok(a.string(mapped).into());
            }
        }
        if s.utf16_len() > j8framework::MAX_STRING_LENGTH / 3 && Self::mapped_units(s, upper) > j8framework::MAX_STRING_LENGTH {
            return Err(a.string_too_long());
        }
        Self::map_text(a, s, if upper { str::to_uppercase } else { str::to_lowercase })
    }

    /// Whether `c` has another case only since Unicode 18, which Rust's tables follow already. The engine follows Unicode 17 throughout, as the
    /// tables of its regular expressions do: /i and `toUpperCase` have to agree. Remove this when those go to 18.
    fn has_newer_case(c: char) -> bool {
        matches!(
            u32::from(c),
            0x277 | 0x27C | 0xA7DD | 0xA7E2 | 0xAB4B | 0xAB4C | 0xAB6C | 0xAB6D | 0x1DF40 | 0x1DF41 | 0x1DF48..=0x1DF4B | 0x1DF4D | 0x1DF4E | 0x1DF51 | 0x1DF52 | 0x1DF68..=0x1DF6F | 0x1DF72..=0x1DF7F | 0x1DF95
        )
    }

    /// `s` with its text mapped by `map`; surrogates without a partner stay as they are.
    pub(crate) fn map_text<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, map: impl Fn(&str) -> String) -> Result<Value<'scope>, Error> {
        let map = |text: &str| {
            if text.is_ascii() || !text.contains(Self::has_newer_case) {
                return map(text);
            }
            text.split_inclusive(Self::has_newer_case).fold(String::with_capacity(text.len()), |mut out, part| {
                let end = part.char_indices().next_back().filter(|(_, c)| Self::has_newer_case(*c)).map_or(part.len(), |(at, _)| at);
                out.push_str(&map(&part[..end]));
                out.push_str(&part[end..]);
                out
            })
        };
        let Some(w) = s.wide().filter(|_| s.lone_surrogates()) else { return Ok(a.try_string(&map(&s))?.into()) };
        let mut out = Vec::with_capacity(w.len());
        let mut run = String::new();
        for c in char::decode_utf16(w.iter().copied()) {
            match c {
                Ok(c) => run.push(c),
                Err(e) => {
                    out.extend(map(&run).encode_utf16());
                    run.clear();
                    out.push(e.unpaired_surrogate());
                }
            }
        }
        out.extend(map(&run).encode_utf16());
        Ok(a.try_string_units(&out)?.into())
    }

    fn trim_units<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, start: bool, end: bool) -> Value<'scope> {
        if let Units::Ascii(b) = s.units() {
            let space = |b: &u8| Self::is_space(char::from(*b));
            let lo = if start { b.iter().take_while(|b| space(b)).count() } else { 0 };
            let hi = if end { b.len() - b[lo..].iter().rev().take_while(|b| space(b)).count() } else { b.len() };
            return Self::cut(a, s, lo..hi).into();
        }
        let w: Vec<u16> = s.encode_utf16().collect();
        let space = |u: &u16| char::from_u32(u32::from(*u)).is_some_and(Self::is_space);
        let lo = if start { w.iter().take_while(|u| space(u)).count() } else { 0 };
        let hi = if end { w.len() - w[lo..].iter().rev().take_while(|u| space(u)).count() } else { w.len() };
        a.slice_units(s, lo..hi).into()
    }

    pub(crate) fn is_space(c: char) -> bool {
        (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
    }

    // UTF-16 code units as native-endian bytes: a byte match at an even offset is a match of whole units
    fn unit_bytes(w: &[u16]) -> &[u8] {
        unsafe { core::slice::from_raw_parts(w.as_ptr().cast::<u8>(), core::mem::size_of_val(w)) }
    }

    fn widened(n: Units<'_>) -> Cow<'_, [u16]> {
        match n {
            Units::Ascii(b) => Cow::Owned(b.iter().map(|&c| u16::from(c)).collect()),
            Units::Wide(w) => Cow::Borrowed(w),
        }
    }

    pub(crate) fn find(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
        let hay = hay.get(from..)?;
        if needle.is_empty() {
            return Some(from);
        }
        let (bytes, nb) = (Self::unit_bytes(hay), Self::unit_bytes(needle));
        // below memmem's short-haystack cutoff its free function skips building a full searcher
        let finder = (bytes.len() >= SHORT).then(|| memmem::Finder::new(nb));
        let mut at = 0;
        while let Some(i) = finder.as_ref().map_or_else(|| memmem::find(&bytes[at..], nb), |f| f.find(&bytes[at..])) {
            let p = at + i;
            if p.is_multiple_of(2) {
                return Some(from + p / 2);
            }
            at = p + 1;
        }
        None
    }

    // the last match starting at or before unit `last`
    fn rfind(hay: &[u16], needle: &[u16], last: usize) -> Option<usize> {
        let hay = hay.get(..last.checked_add(needle.len())?)?;
        if needle.is_empty() {
            return Some(last);
        }
        let (bytes, nb) = (Self::unit_bytes(hay), Self::unit_bytes(needle));
        let finder = (bytes.len() >= SHORT).then(|| memmem::FinderRev::new(nb));
        let mut end = bytes.len();
        while let Some(p) = finder.as_ref().map_or_else(|| memmem::rfind(&bytes[..end], nb), |f| f.rfind(&bytes[..end])) {
            if p.is_multiple_of(2) {
                return Some(p / 2);
            }
            end = p + nb.len() - 1;
        }
        None
    }

    /// The first match of `n` in `s` at or after unit `from`, which is at most the length. It pays for the text up to there and not for all of
    /// it: a program may look for the end of each line of a long text in turn.
    fn search<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, n: JsString<'scope>, from: usize) -> Result<Option<usize>, Error> {
        let found = match (s.units(), n.units()) {
            (Units::Ascii(_), Units::Ascii(_)) => a.par().find_str(&s[from..], &n).map(|i| from + i),
            // a needle with a non-ASCII unit never occurs in an ASCII string
            (Units::Ascii(_), Units::Wide(_)) => None,
            (Units::Wide(h), n) => Self::find(h, &Self::widened(n), from),
        };
        a.work_on(found.unwrap_or(s.utf16_len()).saturating_sub(from))?;
        Ok(found)
    }

    fn string<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        let s: Value<'scope> = match (args.first(), new_target.kind()) {
            (None, _) => a.string("").into(),
            (Some(&v), ValueKind::Undefined) if let ValueKind::Symbol(s) = v.kind() => a.symbol_descriptive(s).into(),
            (Some(&v), _) => a.to_string(v)?.into(),
        };
        a.wrap_primitive(new_target, s, a.context.string_proto)
    }

    fn to_string<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        match this.unwrapped().kind() {
            v @ ValueKind::String(_) => Ok(Value::from(v)),
            _ => Err(a.throw(ErrorKind::Type, "String.prototype.toString requires that 'this' be a String")),
        }
    }

    fn char_at<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let i = Self::position(a, args.at(0))?;
        Ok(i.and_then(|i| s.code_unit(i)).map_or_else(|| a.string("").into(), |u| a.unit_string(u).into()))
    }

    fn char_code_at<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let (ValueKind::String(s), Some(ValueKind::Number(at))) = (this.kind(), args.first().map(|v| v.kind()))
            && at >= 0.0
        {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "past the end is past the end")]
            return Ok(s.code_unit(at as usize).map_or(f64::NAN, f64::from).into());
        }
        let s = Self::this(a, this)?;
        let i = Self::position(a, args.at(0))?;
        Ok(i.and_then(|i| s.code_unit(i)).map_or(f64::NAN, f64::from).into())
    }

    fn index_of<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let n = a.to_string(args.at(0))?;
        let from = Self::clamp(a, args.at(1), s.utf16_len(), 0)?;
        Ok(Self::search(a, s, n, from)?.map_or(Value::Number(-1.0), Self::count))
    }

    fn last_index_of<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let n = a.to_string(args.at(0))?;
        let len = s.utf16_len();
        let num_pos = a.to_number(args.at(1))?;
        let start = if num_pos.is_nan() {
            len
        } else {
            let x = libm::trunc(num_pos);
            let len_f = f64::from(u32::try_from(len).unwrap_or(u32::MAX));
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [0, len]")]
            let r = if x <= 0.0 { 0 } else { x.min(len_f) as usize };
            r
        };
        let Some(from) = len.checked_sub(n.utf16_len()).map(|last| start.min(last)) else {
            return Ok(Value::Number(-1.0));
        };
        let found = match (s.units(), n.units()) {
            (Units::Ascii(h), Units::Ascii(n)) => memmem::rfind(&h[..from + n.len()], n),
            (Units::Ascii(_), Units::Wide(_)) => None,
            (Units::Wide(h), n) => Self::rfind(h, &Self::widened(n), from),
        };
        a.work_on(from.saturating_sub(found.unwrap_or(0)))?;
        Ok(found.map_or(Value::Number(-1.0), Self::count))
    }

    fn needle<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], method: &str) -> Result<(JsString<'scope>, JsString<'scope>), Error> {
        let s = Self::this(a, this)?;
        if crate::regexp::Regexps::is_regexp(a, args.at(0))? {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("First argument to String.prototype.{method} must not be a regular expression")));
        }
        let n = a.to_string(args.at(0))?;
        Ok((s, n))
    }

    fn includes<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (s, n) = Self::needle(a, this, args, "includes")?;
        let len = s.utf16_len();
        let from = Self::clamp(a, args.at(1), len, 0)?;
        Ok(Self::search(a, s, n, from)?.is_some().into())
    }

    fn starts_with<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (s, n) = Self::needle(a, this, args, "startsWith")?;
        let len = s.utf16_len();
        let from = Self::clamp(a, args.at(1), len, 0)?;
        if s.unit_ascii() {
            return Ok(s[from..].starts_with(&**n).into());
        }
        Ok((from + n.utf16_len() <= len && Self::has_at(&s, from, &n)).into())
    }

    fn ends_with<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (s, n) = Self::needle(a, this, args, "endsWith")?;
        let len = s.utf16_len();
        let end = Self::clamp(a, args.at(1), len, len)?;
        if s.unit_ascii() {
            return Ok(s[..end].ends_with(&**n).into());
        }
        Ok((n.utf16_len() <= end && Self::has_at(&s, end - n.utf16_len(), &n)).into())
    }

    /// Whether the units of `n` are in `s` from `at` on, which has as many there.
    fn has_at(s: &JsStr<'_>, at: usize, n: &JsStr<'_>) -> bool {
        match (s.units(), n.units()) {
            (Units::Wide(s), Units::Wide(n)) => s[at..].starts_with(n),
            (s, n) => (0..n.len()).all(|i| s.get(at + i) == n.get(i)),
        }
    }

    fn slice<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let len = s.utf16_len();
        let start = Self::relative(a, args.at(0), len, 0)?;
        let end = Self::relative(a, args.at(1), len, len)?;
        Ok(Self::cut(a, s, start..end.max(start)).into())
    }

    fn substring<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let st = Self::this(a, this)?;
        let len = st.utf16_len();
        let s = Self::clamp(a, args.at(0), len, 0)?;
        let e = Self::clamp(a, args.at(1), len, len)?;
        Ok(Self::cut(a, st, s.min(e)..s.max(e)).into())
    }

    fn at<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let x = a.to_integer_or_infinity(args.at(0))?;
        let len = f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX));
        let i = if x < 0.0 { len + x } else { x };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be in [0, len)")]
        let v = if (0.0..len).contains(&i) { s.code_unit(i as usize).map_or(Value::Undefined, |u| a.unit_string(u).into()) } else { Value::Undefined };
        Ok(v)
    }

    locale_method!(to_locale_upper_case, crate::intl::Cases::to_upper, Self::to_upper_case);

    locale_method!(to_locale_lower_case, crate::intl::Cases::to_lower, Self::to_lower_case);

    fn to_upper_case<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        Self::case(a, s, true)
    }

    fn to_lower_case<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        Self::case(a, s, false)
    }

    fn trim<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        if s.lone_surrogates() {
            return Ok(Self::trim_units(a, s, true, true));
        }
        Ok(a.piece(s, s.trim_matches(Self::is_space)).into())
    }

    fn trim_start<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        if s.lone_surrogates() {
            return Ok(Self::trim_units(a, s, true, false));
        }
        Ok(a.piece(s, s.trim_start_matches(Self::is_space)).into())
    }

    fn trim_end<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        if s.lone_surrogates() {
            return Ok(Self::trim_units(a, s, false, true));
        }
        Ok(a.piece(s, s.trim_end_matches(Self::is_space)).into())
    }

    pub(crate) fn split<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let limit = match args.at(1).kind() {
            ValueKind::Undefined => usize::MAX,
            v => a.to_uint32(Value::from(v))? as usize,
        };
        let mut items = Charged::new();
        let mut put = |a: &Scope<'scope, '_>, v: Value<'scope>| items.push(a, v, 0).map_err(|Refused| Refused::array(a));
        match args.at(0).kind() {
            ValueKind::Undefined if limit == 0 => {}
            ValueKind::Undefined => put(a, s.into())?,
            sep => {
                let sep = a.to_string(Value::from(sep))?;
                if sep.is_empty() {
                    if s.unit_ascii() {
                        for &c in s.as_bytes().iter().take(limit) {
                            put(a, a.unit_string(u16::from(c)).into())?;
                        }
                    } else {
                        for c in s.encode_utf16().take(limit) {
                            put(a, a.unit_string(c).into())?;
                        }
                    }
                } else if s.lone_surrogates() || sep.lone_surrogates() {
                    Self::split_units(a, &s.units().to_wide(), &sep.units().to_wide(), limit, &mut put)?;
                } else {
                    Self::split_by(a, s, &sep, limit, &mut put)?;
                }
            }
        }
        let (items, _charge) = items.into_parts();
        Ok(a.array(items).into())
    }

    /// [`Self::split`] of a text by a text.
    pub(crate) fn quick_split<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        let plain = this.as_string().is_some() && args.at(0).as_string().is_some() && matches!(args.at(1).kind(), ValueKind::Undefined | ValueKind::Number(_));
        plain.then(|| Self::split(a, this, args).ok()).flatten()
    }

    /// Where there are halves of pairs, which have no UTF-8.
    fn split_units<'scope>(a: &Scope<'scope, '_>, text: &[u16], sep: &[u16], limit: usize, put: &mut impl FnMut(&Scope<'scope, '_>, Value<'scope>) -> Result<(), Error>) -> Result<(), Error> {
        a.work_on(size_of_val(text))?;
        let (mut n, mut from, mut at) = (0, 0, 0);
        while n < limit && at + sep.len() <= text.len() {
            if text[at..].starts_with(sep) {
                put(a, Self::from_units(a, &text[from..at]))?;
                n += 1;
                at += sep.len();
                from = at;
            } else {
                at += 1;
            }
        }
        if n < limit {
            put(a, Self::from_units(a, &text[from..]))?;
        }
        Ok(())
    }

    // UTF-8 on both sides: every byte match starts and ends on a char boundary, as str::split finds them
    fn split_by<'scope>(a: &Scope<'scope, '_>, s: JsString<'scope>, sep: &str, limit: usize, put: &mut impl FnMut(&Scope<'scope, '_>, Value<'scope>) -> Result<(), Error>) -> Result<(), Error> {
        let text: &str = &s;
        let (bytes, nb) = (text.as_bytes(), sep.as_bytes());
        // one searcher for every occurrence
        let finder = (bytes.len() >= SHORT).then(|| memmem::Finder::new(nb));
        let mut n = 0;
        let mut at = 0;
        while let Some(i) = finder.as_ref().map_or_else(|| memmem::find(&bytes[at..], nb), |f| f.find(&bytes[at..])) {
            if n == limit {
                return Ok(());
            }
            put(a, a.piece(s, &text[at..at + i]).into())?;
            n += 1;
            at += i + nb.len();
        }
        if n < limit {
            put(a, a.piece(s, &text[at..]).into())?;
        }
        Ok(())
    }

    fn repeat<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let n = a.to_integer_or_infinity(args.at(0))?;
        if n < 0.0 || n.is_infinite() {
            return Err(a.throw(ErrorKind::Range, "Invalid count value"));
        }
        if s.is_empty() || n == 0.0 {
            return Ok(a.string("").into());
        }
        #[expect(clippy::cast_precision_loss, reason = "length comparison; precision is sufficient")]
        let total = s.encode_utf16().count() as f64 * n;
        if total > MAX_STRING_LENGTH {
            return Err(a.throw(ErrorKind::Range, "Invalid string length"));
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked non-negative and the product within the string limit")]
        let n = n as usize;
        if s.lone_surrogates() {
            return Ok(a.try_string_units(&s.units().to_wide().repeat(n))?.into());
        }
        Ok(a.try_string(&s.repeat(n))?.into())
    }

    fn pad<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], start: bool) -> Result<Value<'scope>, Error> {
        let s = Self::this(a, this)?;
        let target = libm::trunc(a.to_number(args.at(0))?);
        let fill = match args.at(1).kind() {
            ValueKind::Undefined => a.string(" "),
            v => a.to_string(Value::from(v))?,
        };
        #[expect(clippy::cast_precision_loss, reason = "length comparison; precision is sufficient")]
        let len = s.utf16_len() as f64;
        if target.is_nan() || target <= len || fill.is_empty() {
            return Ok(s.into());
        }
        if target > MAX_STRING_LENGTH {
            return Err(a.throw(ErrorKind::Range, "Invalid string length"));
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be in (len, string limit]")]
        let target = target as usize;
        if s.is_ascii() && fill.is_ascii() {
            let pad = fill.chars().cycle().take(target - s.len());
            let mut out = String::with_capacity(target);
            if start {
                out.extend(pad);
                out.push_str(&s);
            } else {
                out.push_str(&s);
                out.extend(pad);
            }
            return Ok(a.try_string(&out)?.into());
        }
        let u: Vec<u16> = s.encode_utf16().collect();
        let fill: Vec<u16> = fill.encode_utf16().collect();
        let pad: Vec<u16> = fill.iter().copied().cycle().take(target - u.len()).collect();
        let out = if start { [pad, u].concat() } else { [u, pad].concat() };
        Ok(a.try_string_units(&out)?.into())
    }

    /// [`Self::pad`] for ASCII texts that are short afterwards.
    fn quick_pad<'scope, const START: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        const SHORT: usize = 64;
        let s = this.as_string().filter(|s| s.is_ascii())?;
        let target = args.first()?.as_number()?;
        let given = match args.get(1).filter(|&&v| v != Value::Undefined) {
            Some(fill) => Some(fill.as_string().filter(|fill| fill.is_ascii() && !fill.is_empty())?),
            None => None,
        };
        let fill = given.as_ref().map_or(" ", |fill| fill.as_str()).as_bytes();
        if !(0.0..=64.0).contains(&target) {
            return None;
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "from 0 to 64")]
        let target = target as usize;
        if target <= s.len() {
            return Some(this);
        }
        let more = target - s.len();
        let mut text = [0u8; SHORT];
        let (own, pad) = if START { (more, 0) } else { (0, s.len()) };
        text[own..own + s.len()].copy_from_slice(s.as_bytes());
        for (to, &b) in text[pad..pad + more].iter_mut().zip(fill.iter().cycle()) {
            *to = b;
        }
        Some(a.name_text(core::str::from_utf8(&text[..target]).ok()?).into())
    }

    fn pad_start<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::pad(a, this, args, true)
    }

    fn pad_end<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::pad(a, this, args, false)
    }

    fn concat<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let mut s = Self::this(a, this)?;
        for &v in args {
            let next = a.to_string(v)?;
            s = a.concat_strings(s, next)?;
        }
        Ok(s.into())
    }

    fn number<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        let n = match args.first() {
            None => 0.0,
            Some(&v) => match a.to_numeric(v)? {
                j8framework::Numeric::Number(x) => x,
                j8framework::Numeric::BigInt(b) => num_traits::ToPrimitive::to_f64(&b.0).unwrap_or(f64::NAN),
            },
        };
        a.wrap_primitive(new_target, n.into(), a.context.number_proto)
    }

    fn is_integer<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(matches!(args.at(0).kind(), ValueKind::Number(x) if x.is_finite() && libm::trunc(x) == x).into())
    }

    fn is_safe_integer<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(matches!(args.at(0).kind(), ValueKind::Number(x) if x.is_finite() && libm::trunc(x) == x && libm::fabs(x) <= MAX_SAFE_INTEGER).into())
    }

    fn number_is_nan<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(matches!(args.at(0).kind(), ValueKind::Number(x) if x.is_nan()).into())
    }

    /// `x`, which is not negative, in another base than ten: with as many digits as tell it from the numbers beside it, as in other engines.
    fn digits(x: f64, radix: f64) -> Vec<u8> {
        const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "in [0, radix)")]
        let digit = |d: f64| d as usize;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, clippy::float_cmp, reason = "it is compared")]
        if (x as u64) as f64 == x && x <= MAX_SAFE_INTEGER {
            let (mut left, radix, mut all) = (x as u64, radix as u64, Vec::with_capacity(16));
            loop {
                all.push(DIGITS[(left % radix) as usize]);
                left /= radix;
                if left == 0 {
                    all.reverse();
                    return all;
                }
            }
        }
        let mut int = libm::trunc(x);
        let mut frac = x - int;
        let mut delta = (0.5 * (x.next_up() - x)).max(0f64.next_up());
        let mut after = Vec::new();
        while frac >= delta {
            frac *= radix;
            delta *= radix;
            let d = digit(frac);
            after.push(d);
            #[expect(clippy::cast_precision_loss, reason = "below 36")]
            let whole = d as f64;
            frac -= whole;
            if (frac > 0.5 || (frac == 0.5 && d % 2 == 1)) && frac + delta > 1.0 {
                // Up, and the digits before too where one is the largest.
                while after.last().is_some_and(|&d| d + 1 == digit(radix)) {
                    after.pop();
                }
                match after.last_mut() {
                    Some(d) => *d += 1,
                    None => int += 1.0,
                }
                break;
            }
        }
        let mut digits = Vec::new();
        // What is beyond the 53 bits of a number is not known.
        while int / radix >= 9_007_199_254_740_992.0 {
            int /= radix;
            digits.push(b'0');
        }
        loop {
            let rest = libm::fmod(int, radix);
            digits.push(DIGITS[digit(rest)]);
            int = (int - rest) / radix;
            if int <= 0.0 {
                break;
            }
        }
        digits.reverse();
        if !after.is_empty() {
            digits.push(b'.');
            digits.extend(after.iter().map(|&d| DIGITS[d]));
        }
        digits
    }

    fn number_to_string<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let Some(x) = this.unwrapped().as_number() else {
            return Err(a.throw(ErrorKind::Type, "Number.prototype.toString requires that 'this' be a Number"));
        };
        let radix = match args.at(0).kind() {
            ValueKind::Undefined => 10.0,
            r => a.to_integer_or_infinity(Value::from(r))?,
        };
        if !(2.0..=36.0).contains(&radix) {
            return Err(a.throw(ErrorKind::Range, "toString() radix must be between 2 and 36"));
        }
        #[expect(clippy::float_cmp, reason = "a whole number")]
        if radix == 10.0 || !x.is_finite() {
            return Ok(a.to_string(Value::Number(x))?.into());
        }
        let (neg, x) = (x < 0.0, libm::fabs(x));
        let digits = Self::digits(x, radix);
        let s = String::from_utf8(digits).unwrap_or_default();
        Ok(a.string_from(&if neg { alloc::format!("-{s}") } else { s }, true).into())
    }

    fn number_value_of<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        match this.unwrapped().kind() {
            v @ ValueKind::Number(_) => Ok(Value::from(v)),
            _ => Err(a.throw(ErrorKind::Type, "Number.prototype.valueOf requires that 'this' be a Number")),
        }
    }
}

impl Installer<'_, '_> {
    pub(crate) fn string(&mut self) {
        let proto = self.context.string_proto;
        proto.borrow_mut(self.mc).kind = j8framework::ObjectKind::Primitive(self.text(""));
        let ctor = self.constructor("String", Strings::string, proto, 1);
        self.quick_call(ctor, |a, _, args| match args.first()?.kind() {
            ValueKind::String(_) => Some(args[0]),
            ValueKind::Number(_) | ValueKind::Undefined | ValueKind::Null | ValueKind::Bool(_) => a.to_string(args[0]).ok().map(Value::from),
            _ => None,
        });
        let methods: [(&str, j8framework::NativeFn, u32); 24] = [
            ("toString", Strings::to_string, 0),
            ("valueOf", Strings::to_string, 0),
            ("charAt", Strings::char_at, 1),
            ("indexOf", Strings::index_of, 1),
            ("lastIndexOf", Strings::last_index_of, 1),
            ("includes", Strings::includes, 1),
            ("startsWith", Strings::starts_with, 1),
            ("endsWith", Strings::ends_with, 1),
            ("slice", Strings::slice, 2),
            ("substring", Strings::substring, 2),
            ("at", Strings::at, 1),
            ("toUpperCase", Strings::to_upper_case, 0),
            ("toLowerCase", Strings::to_lower_case, 0),
            ("trim", Strings::trim, 0),
            ("trimStart", Strings::trim_start, 0),
            ("trimEnd", Strings::trim_end, 0),
            ("split", Strings::split, 2),
            ("repeat", Strings::repeat, 1),
            ("padStart", Strings::pad_start, 1),
            ("padEnd", Strings::pad_end, 1),
            ("concat", Strings::concat, 1),
            ("toLocaleUpperCase", Strings::to_locale_upper_case, 0),
            ("toLocaleLowerCase", Strings::to_locale_lower_case, 0),
            ("trimLeft", Strings::trim_start, 0),
        ];
        for (name, f, n) in methods {
            self.method(proto, name, f, n);
            if name == "charAt" {
                let name = "charCodeAt";
                let code = self.context.reading_native(self.mc, Strings::char_code_at, name, 1, j8framework::Reads::CharCodeAt);
                proto.define(self.mc, name, j8framework::Property::hidden(code.into()));
            }
        }
        for name in ["toString", "valueOf"] {
            self.quick(proto, name, |_, this, _| this.as_string().map(|_| this));
        }
        self.quick(proto, "charAt", quick_text!(Strings::char_at));
        self.quick(proto, "indexOf", quick_search!(Strings::index_of, |a: &mut Scope<'_, '_>, s: &str, n: &str| a.par().find_str(s, n).map_or(Value::Number(-1.0), Strings::count)));
        self.quick(proto, "lastIndexOf", quick_text!(Strings::last_index_of));
        self.quick(proto, "includes", quick_search!(Strings::includes, |a: &mut Scope<'_, '_>, s: &str, n: &str| a.par().find_str(s, n).is_some().into()));
        self.quick(proto, "startsWith", quick_search!(Strings::starts_with, |_: &mut Scope<'_, '_>, s: &str, n: &str| s.starts_with(n).into()));
        self.quick(proto, "endsWith", quick_search!(Strings::ends_with, |_: &mut Scope<'_, '_>, s: &str, n: &str| s.ends_with(n).into()));
        self.quick(proto, "slice", quick_text!(Strings::slice));
        self.quick(proto, "substring", quick_text!(Strings::substring));
        self.quick(proto, "at", quick_text!(Strings::at));
        self.quick(proto, "toLowerCase", quick_text!(Strings::to_lower_case));
        self.quick(proto, "toUpperCase", quick_text!(Strings::to_upper_case));
        self.quick(proto, "trim", quick_text!(Strings::trim));
        self.quick(proto, "padStart", Strings::quick_pad::<true>);
        self.quick(proto, "padEnd", Strings::quick_pad::<false>);
    }

    pub(crate) fn number(&mut self) {
        let proto = self.context.number_proto;
        proto.borrow_mut(self.mc).kind = j8framework::ObjectKind::Primitive(0.0.into());
        let ctor = self.constructor("Number", Strings::number, proto, 1);
        self.quick_call(ctor, |a, _, args| match args.first()?.kind() {
            ValueKind::Number(n) => Some(n.into()),
            ValueKind::Bool(b) => Some(f64::from(u8::from(b)).into()),
            ValueKind::Null => Some(0.0.into()),
            ValueKind::Undefined => Some(f64::NAN.into()),
            ValueKind::String(_) => a.to_number(args[0]).ok().map(Value::from),
            _ => None,
        });
        self.method(ctor, "isInteger", Strings::is_integer, 1);
        self.quick(ctor, "isInteger", |a, this, args| Strings::is_integer(a, this, args).ok());
        self.method(ctor, "isSafeInteger", Strings::is_safe_integer, 1);
        self.method(ctor, "isNaN", Strings::number_is_nan, 1);
        self.quick(ctor, "isNaN", |a, this, args| Strings::number_is_nan(a, this, args).ok());
        self.fixed(ctor, "MAX_SAFE_INTEGER", MAX_SAFE_INTEGER.into());
        self.fixed(ctor, "MIN_SAFE_INTEGER", (-MAX_SAFE_INTEGER).into());
        self.fixed(ctor, "EPSILON", f64::EPSILON.into());
        self.fixed(ctor, "MAX_VALUE", f64::MAX.into());
        self.fixed(ctor, "MIN_VALUE", f64::from_bits(1).into());
        self.fixed(ctor, "POSITIVE_INFINITY", f64::INFINITY.into());
        self.fixed(ctor, "NEGATIVE_INFINITY", f64::NEG_INFINITY.into());
        self.fixed(ctor, "NaN", f64::NAN.into());
        self.method(proto, "toString", Strings::number_to_string, 1);
        self.method(proto, "valueOf", Strings::number_value_of, 0);
    }
}
