//! Making and joining strings.

use core::cell::Cell;
use core::num::NonZeroUsize;

use super::errors::ErrorKind;
use super::numbers::{integer_digits, number_text};
use super::operators::BinaryOp;
use crate::ValueKind;
use crate::{Error, Handle, JsString, Scope, ScopeLocal, Trace, Tracer, Value};

impl<'scope> Scope<'scope, '_> {
    pub fn unit_string(&self, u: u16) -> JsString<'scope> {
        match self.context.chars.get(usize::from(u)) {
            Some(&s) => s,
            None => self.string_units(&[u]),
        }
    }

    /// Host APIs often return the same short text repeatedly. Reuse the realm's
    /// existing ASCII entries, which are invalidated on a collection.
    pub fn string(&self, s: &str) -> JsString<'scope> {
        if s.is_ascii() { self.known_text(s) } else { crate::JsStr::alloc_known(self.mc, s, false) }
    }

    /// A string from text a program built (it may be arbitrarily long): a RangeError past [`crate::MAX_STRING_LENGTH`] code units or when the heap
    /// cannot hold it, where [`Scope::string`] would panic.
    pub fn try_string(&self, s: &str) -> Result<JsString<'scope>, Error> {
        self.work_on(s.len())?;
        crate::JsStr::try_alloc(self.mc, s).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// As [`Scope::try_string`] for UTF-16 code units.
    pub fn try_string_units(&self, units: &[u16]) -> Result<JsString<'scope>, Error> {
        self.work_on(size_of_val(units))?;
        crate::JsStr::try_alloc_units(self.mc, units).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// As [`Scope::try_string`] for a text built piece by piece.
    pub fn built_string(&self, text: crate::TextBuilder) -> Result<JsString<'scope>, Error> {
        self.work_on(text.units())?;
        text.finish(self.mc).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// `a + b` for two strings: a RangeError past [`crate::MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub fn concat_strings(&self, a: JsString<'scope>, b: JsString<'scope>) -> Result<JsString<'scope>, Error> {
        crate::JsStr::try_concat(self.mc, a, b).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// The `texts` one after another with `between` between them: a RangeError as for [`Scope::try_string`].
    pub fn join_strings(&self, texts: &[crate::JoinPart<'_, 'scope>], between: JsString<'scope>) -> Result<JsString<'scope>, Error> {
        crate::JsStr::try_join(self.mc, texts, &between).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// The RangeError for a string that cannot be made.
    #[cold]
    pub fn string_too_long(&self) -> Error {
        self.throw(ErrorKind::Range, "Invalid string length")
    }

    pub fn slice_units(&self, of: JsString<'scope>, r: core::ops::Range<usize>) -> JsString<'scope> {
        crate::JsStr::slice_units(self.mc, of, r, self.counted)
    }

    pub fn string_units(&self, units: &[u16]) -> JsString<'scope> {
        crate::JsStr::alloc_units(self.mc, units)
    }

    /// A string of text that was just made, such as a number, a date or the result of a replacement. It is hardly ever the same as one before,
    /// so that it does not take the place of others among those that [`Self::string`] finds again.
    pub fn string_from(&self, text: &str, ascii: bool) -> JsString<'scope> {
        crate::JsStr::alloc_known(self.mc, text, ascii)
    }

    pub fn piece(&self, of: JsString<'scope>, piece: &str) -> JsString<'scope> {
        crate::JsStr::piece(self.mc, of, piece)
    }

    /// `lhs + rhs` when one is a string and the other a primitive that needs no conversion: None for other operands, a RangeError when the result
    /// would be too long.
    #[inline]
    pub(crate) fn try_concat(&self, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let made = match (lhs.kind(), rhs.kind()) {
            (ValueKind::String(a), ValueKind::String(b)) => match self.short_concat(a, b.unit_ascii().then(|| b.as_bytes()), false) {
                Some(s) => Ok(s),
                None => crate::JsStr::try_concat(self.mc, a, b),
            },
            (ValueKind::String(s), ValueKind::Number(x)) => self.concat_number(s, x, false),
            (ValueKind::Number(x), ValueKind::String(s)) => self.concat_number(s, x, true),
            (ValueKind::String(s), _) => match Self::primitive_bytes(rhs) {
                Some(t) => self.concat_ascii(s, t, false),
                None => return Ok(None),
            },
            (_, ValueKind::String(s)) => match Self::primitive_bytes(lhs) {
                Some(t) => self.concat_ascii(s, t, true),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        match made {
            Ok(s) => Ok(Some(Value::String(s))),
            Err(crate::StringTooLong) => Err(self.string_too_long()),
        }
    }

    /// `lhs + rhs` if one is a string and the other no object, and the result takes little memory.
    pub fn add_texts(&self, lhs: Value<'scope>, rhs: Value<'scope>) -> Option<Value<'scope>> {
        /// Longer ones may have to wait for a collection.
        const COPIED: usize = 4096;
        if let (Some(a), Some(b)) = (lhs.as_string(), rhs.as_string())
            && let Some(longer) = crate::JsStr::extended(self.mc, a, b)
        {
            return Some(longer.into());
        }
        let long = |v: Value<'scope>| match v.kind() {
            ValueKind::String(s) => s.byte_len(),
            _ => 0,
        };
        if long(lhs) + long(rhs) > COPIED && !matches!((lhs.kind(), rhs.kind()), (ValueKind::String(a), ValueKind::String(b)) if (b.unit_ascii() || !a.unit_ascii()) && a.has_room(b.byte_len())) {
            return None;
        }
        self.try_concat(lhs, rhs).ok()?
    }

    /// The parts of a template as one string. All were asked for their text already if they are objects, but for the last.
    pub fn join_template(&mut self, parts: &mut [Value<'scope>]) -> Result<Value<'scope>, Error> {
        for part in &mut *parts {
            if matches!(part.kind(), ValueKind::Object(_) | ValueKind::Symbol(_) | ValueKind::BigInt(_)) {
                *part = self.to_string(*part)?.into();
            }
        }
        if let [only] = parts {
            return Ok(self.to_string(*only)?.into());
        }
        if let Some(text) = self.join_short(parts) {
            return Ok(text.into());
        }
        let mut all = Value::String(self.context.empty);
        for &part in &*parts {
            all = self.concat_add(all, part)?.0;
        }
        Ok(all)
    }

    /// The parts of a template as one string, if that is short and ASCII and none of them is an object, a symbol or a big number.
    pub fn join_short(&self, parts: &[Value<'scope>]) -> Option<JsString<'scope>> {
        /// Longer texts are put together one by one, which can write into the room after the first one.
        const SHORT: usize = 256;
        let mut text = [0u8; SHORT];
        let mut len = 0;
        let mut add = |bytes: &[u8]| {
            let Some(to) = text.get_mut(len..len + bytes.len()) else { return false };
            to.copy_from_slice(bytes);
            len += bytes.len();
            true
        };
        let fits = parts.iter().all(|&part| match part.kind() {
            ValueKind::String(s) => s.unit_ascii() && add(s.as_bytes()),
            ValueKind::Number(x) => {
                let mut buf = [0u8; 20];
                match integer_digits(x, &mut buf) {
                    Some(digits) => add(digits),
                    None => add(number_text(x).as_str().as_bytes()),
                }
            }
            _ => Self::primitive_bytes(part).is_some_and(&mut add),
        });
        if !fits {
            return None;
        }
        // Sanderling: template strings are overwhelmingly ephemeral (HTML/CSS/URLs/IDs);
        // allocate directly instead of polluting `KnownShapes::texts` and evicting hot keys.
        match len {
            0 => Some(self.context.empty),
            1 => Some(self.context.chars[usize::from(text[0])]),
            _ => core::str::from_utf8(&text[..len]).ok().map(|text| crate::JsStr::alloc_known(self.mc, text, true)),
        }
    }

    /// The string with this text, for a name: if it is short, the same one as the last time.
    pub fn name_text(&self, text: &str) -> JsString<'scope> {
        self.string(text)
    }

    /// As [`Self::name_text`] for a string constant of a program, which its function keeps in `kept` from the first use on.
    #[inline]
    pub fn kept_name(&self, kept: &KeptString, text: &str) -> JsString<'scope> {
        if let Some(s) = kept.get() {
            return s;
        }
        self.kept_name_miss(kept, text)
    }

    #[cold]
    fn kept_name_miss(&self, kept: &KeptString, text: &str) -> JsString<'scope> {
        match text.as_bytes() {
            [] => {
                kept.set_handle(self.context.empty_handle);
                return self.context.empty;
            }
            &[b] if b < 128 => {
                let i = usize::from(b);
                kept.set_handle(self.context.char_handles[i]);
                return self.context.chars[i];
            }
            _ => {}
        }
        if text.is_ascii() && text.len() <= crate::JsStr::SHORT {
            let (h, s) = self.context.known_shapes.const_handle(self.mc, text);
            kept.set_handle(h);
            return s;
        }
        let s = crate::JsStr::alloc_known(self.mc, text, text.is_ascii());
        kept.set_handle(self.mc.gc_scope().handle_to(s));
        s
    }

    /// The string with this ASCII text, if it is short the same one as the last time.
    fn known_text(&self, text: &str) -> JsString<'scope> {
        match text.len() {
            0 => self.context.empty,
            1 => self.context.chars[usize::from(text.as_bytes()[0])],
            2..=crate::JsStr::SHORT => self.context.known_shapes.text(self.mc, text),
            _ => crate::JsStr::alloc_known(self.mc, text, true),
        }
    }

    /// `s` and the ASCII text `extra`, if both together are short and `s` is ASCII, too.
    #[inline]
    fn short_concat(&self, s: JsString<'scope>, extra: Option<&[u8]>, extra_first: bool) -> Option<JsString<'scope>> {
        let extra = extra?;
        let (first, second) = if extra_first { (extra, s.as_bytes()) } else { (s.as_bytes(), extra) };
        let len = first.len() + second.len();
        if first.is_empty() || second.is_empty() || len > crate::JsStr::SHORT || !s.unit_ascii() {
            return None;
        }
        let mut text = [0u8; crate::JsStr::SHORT];
        text[..first.len()].copy_from_slice(first);
        text[first.len()..len].copy_from_slice(second);
        Some(self.context.known_shapes.text(self.mc, core::str::from_utf8(&text[..len]).ok()?))
    }

    fn concat_ascii(&self, s: JsString<'scope>, extra: &[u8], extra_first: bool) -> Result<JsString<'scope>, crate::StringTooLong> {
        match self.short_concat(s, Some(extra), extra_first) {
            Some(s) => Ok(s),
            None => crate::JsStr::try_concat_ascii(self.mc, s, extra, extra_first),
        }
    }

    /// The text of `v` if that is `null`, `undefined`, `true` or `false`, the same string each time.
    #[inline]
    pub fn primitive_text(&self, v: Value<'scope>) -> Option<JsString<'scope>> {
        // Sanderling: return pre-allocated primitive string singletons directly instead of
        // hashing and probing `KnownShapes::texts`.
        match v.kind() {
            ValueKind::Bool(true) => Some(self.context.true_str),
            ValueKind::Bool(false) => Some(self.context.false_str),
            ValueKind::Null => Some(self.context.null_str),
            ValueKind::Undefined | ValueKind::Uninit => Some(self.context.type_names[0]),
            _ => None,
        }
    }

    fn primitive_bytes(v: Value<'scope>) -> Option<&'static [u8]> {
        match v.kind() {
            ValueKind::Bool(true) => Some(b"true"),
            ValueKind::Bool(false) => Some(b"false"),
            ValueKind::Null => Some(b"null"),
            ValueKind::Undefined | ValueKind::Uninit => Some(b"undefined"),
            _ => None,
        }
    }

    #[inline]
    pub fn concat_add(&mut self, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<(Value<'scope>, bool), Error> {
        if let (Some(x), Some(y)) = (lhs.as_number(), rhs.as_number()) {
            return Ok((Value::Number(x + y), true));
        }
        if let Some(v) = self.try_concat(lhs, rhs)? {
            return Ok((v, true));
        }
        let keep = lhs.as_object().is_none() && rhs.as_object().is_none();
        Ok((self.binary(BinaryOp::Add, lhs, rhs)?, keep))
    }

    /// The text of a number, which is the same string as the last time if that was not long ago.
    #[inline]
    pub fn number_string(&self, x: f64) -> JsString<'scope> {
        self.context.known_shapes.number(self.mc, x, || crate::JsStr::alloc_known(self.mc, &number_text(x), true))
    }

    #[inline]
    fn concat_number(&self, s: JsString<'scope>, x: f64, number_first: bool) -> Result<JsString<'scope>, crate::StringTooLong> {
        if s.byte_len() == 0 {
            return Ok(self.number_string(x));
        }
        let mut buf = [0u8; 20];
        if let Some(digits) = integer_digits(x, &mut buf) {
            return self.concat_ascii(s, digits, number_first);
        }
        self.concat_number_slow(s, x, number_first)
    }

    #[cold]
    #[inline(never)]
    fn concat_number_slow(&self, s: JsString<'scope>, x: f64, number_first: bool) -> Result<JsString<'scope>, crate::StringTooLong> {
        let digits = number_text(x);
        crate::JsStr::try_concat_ascii(self.mc, s, digits.as_str().as_bytes(), number_first)
    }

    /// A string constant of a program. Its function keeps it in `kept` from the first use on.
    #[inline]
    pub fn constant_string(&self, kept: &KeptString, text: &str) -> JsString<'scope> {
        if let Some(s) = kept.get() {
            return s;
        }
        self.constant_string_miss(kept, text)
    }

    #[cold]
    fn constant_string_miss(&self, kept: &KeptString, text: &str) -> JsString<'scope> {
        // Sanderling: reuse pre-allocated singleton handles (`empty`, ASCII `chars`, `TYPE_NAMES`)
        // and the realm's 2-way `const_handles` cache so repeated constants across functions share
        // one GC handle entry instead of claiming duplicates or re-interning.
        match text.as_bytes() {
            [] => {
                kept.set_handle(self.context.empty_handle);
                return self.context.empty;
            }
            &[b] if b < 128 => {
                let i = usize::from(b);
                kept.set_handle(self.context.char_handles[i]);
                return self.context.chars[i];
            }
            _ => {}
        }
        if matches!(text.len(), 6..=9)
            && let Some(s) = self.type_name(text)
            && let Some(at) = self.context.type_names[..Self::TYPE_NAMES.len()].iter().position(|&t| ScopeLocal::ptr_eq(t, s))
        {
            kept.set_handle(self.context.type_name_handles[at]);
            return s;
        }
        if text.is_ascii() && text.len() <= crate::JsStr::SHORT {
            let (h, s) = self.context.known_shapes.const_handle(self.mc, text);
            kept.set_handle(h);
            return s;
        }
        let s = crate::JsStr::alloc_known(self.mc, text, text.is_ascii());
        kept.set_handle(self.mc.gc_scope().handle_to(s));
        s
    }

    /// As [`Scope::constant_string`], for one with half of a surrogate pair.
    #[inline]
    pub fn constant_units(&self, kept: &KeptString, units: &[u16]) -> JsString<'scope> {
        if let Some(s) = kept.get() {
            return s;
        }
        match units {
            [] => {
                kept.set_handle(self.context.empty_handle);
                self.context.empty
            }
            &[u] if u < 128 => {
                let i = usize::from(u);
                kept.set_handle(self.context.char_handles[i]);
                self.context.chars[i]
            }
            _ => {
                let s = self.string_units(units);
                kept.set_handle(self.mc.gc_scope().handle_to(s));
                s
            }
        }
    }
}

/// A place for a string outside of the heap, in something that is traced: nothing at first.
#[derive(Default)]
pub struct KeptString(Cell<Option<NonZeroUsize>>);

impl KeptString {
    #[inline]
    fn handle<'scope>(&self) -> Option<Handle<'scope, crate::JsStr<'scope>>> {
        // SAFETY: the id of a handle, which lives for as long as this is traced.
        self.0.get().map(|id| unsafe { Handle::from_id(id.get()) })
    }

    /// The string, if there is one.
    #[inline]
    pub fn get<'scope>(&self) -> Option<JsString<'scope>> {
        self.handle().map(Handle::get)
    }

    #[inline]
    fn set_handle<'scope>(&self, h: Handle<'scope, crate::JsStr<'scope>>) {
        self.0.set(NonZeroUsize::new(h.id()));
    }

    pub fn trace(&self, t: &mut Tracer<'_>) {
        if let Some(h) = self.handle() {
            h.trace(t);
        }
    }
}
