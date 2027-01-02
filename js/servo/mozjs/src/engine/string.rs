/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Strings, symbols, property ids and conversions of values.

use super::*;
use crate::sys::jsid::{IntId, StringId, SymbolId};

/// The property key an id stands for.
pub(crate) fn to_key(a: &Scope, id: root::jsid) -> PropertyKey {
    if id.is_int() {
        PropertyKey::String(a.string(&id.to_int().to_string()))
    } else if id.is_symbol() {
        PropertyKey::Symbol(to_symbol(id.to_symbol()))
    } else {
        PropertyKey::String(to_str(id.to_string()))
    }
}

/// The index a property name stands for, if SpiderMonkey keeps it as an integer id.
fn index_of(name: &str) -> Option<i32> {
    let digits = name.as_bytes();
    if !matches!(digits, [b'0'] | [b'1'..=b'9', ..]) || digits.len() > 10 {
        return None;
    }
    name.parse().ok()
}

pub(crate) fn from_key(key: PropertyKey) -> root::jsid {
    match key {
        PropertyKey::Symbol(s) => SymbolId(from_symbol(s)),
        PropertyKey::String(s) => string_id(s),
    }
}

/// The id of the property named `name`.
pub(crate) fn id_of(cx: &Cx, name: &str) -> root::jsid {
    index_of(name).map_or_else(|| StringId(from_str(cx.roots.names.get(cx.scope(), name))), IntId)
}

/// Strings for names that scripts asked host objects for, as they do for the same few again and again.
/// A collection forgets them.
pub(crate) struct Names([Cell<Option<Str>>; 64]);

impl Default for Names {
    fn default() -> Self {
        Self([const { Cell::new(None) }; 64])
    }
}

impl Names {
    fn get(&self, a: &Scope, name: &str) -> Str {
        let [first, .., last] = name.as_bytes() else { return a.string(name) };
        let hash = name.len() + usize::from(*first) * 7 + usize::from(*last) * 31;
        let place = &self.0[hash % self.0.len()];
        if let Some(known) = place.get() {
            if known.get().as_str() == name {
                return known;
            }
        }
        let made = a.string(name);
        place.set(Some(made));
        made
    }

    pub fn clear(&self) {
        self.0.iter().for_each(|place| place.set(None));
    }
}

pub(crate) fn string_id(s: Str) -> root::jsid {
    index_of(s.get().as_str()).map_or_else(|| StringId(from_str(s)), IntId)
}

/// A string of UTF-16 code units, which may have lone surrogates.
fn from_units(a: &Scope, units: &[u16]) -> Str {
    a.string_units(units)
}

fn from_latin1(a: &Scope, bytes: &[u8]) -> Str {
    match std::str::from_utf8(bytes) {
        Ok(s) if s.is_ascii() => a.string(s),
        _ => a.string(&bytes.iter().map(|b| char::from(*b)).collect::<String>()),
    }
}

unsafe fn slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 { &[] } else { std::slice::from_raw_parts(p, n) }
}

pub(crate) unsafe fn JS_NewStringCopyN(
    cx: *mut root::JSContext,
    s: *const c_char,
    n: usize,
) -> *mut root::JSString {
    from_str(from_latin1(Cx::from_raw(cx).scope(), slice(s.cast(), n)))
}

pub(crate) unsafe fn JS_NewStringCopyUTF8N(
    cx: *mut root::JSContext,
    s: *const root::JS::UTF8Chars,
) -> *mut root::JSString {
    let range = &(*s)._base;
    let start = range.mStart.mPtr.cast::<u8>();
    let bytes = slice(start, range.mEnd.mPtr as usize - start as usize);
    from_str(Cx::from_raw(cx).scope().string(&String::from_utf8_lossy(bytes)))
}

pub(crate) unsafe fn JS_NewUCStringCopyN(
    cx: *mut root::JSContext,
    s: *const u16,
    n: usize,
) -> *mut root::JSString {
    from_str(from_units(Cx::from_raw(cx).scope(), slice(s, n)))
}

pub(crate) unsafe fn JS_AtomizeStringN(
    cx: *mut root::JSContext,
    s: *const c_char,
    length: usize,
) -> *mut root::JSString {
    JS_NewStringCopyN(cx, s, length)
}

/// Pinned strings live as long as the runtime.
pub(crate) unsafe fn JS_AtomizeAndPinString(
    cx: *mut root::JSContext,
    s: *const c_char,
) -> *mut root::JSString {
    let engine = Cx::from_raw(cx);
    let bytes = CStr::from_ptr(s).to_bytes();
    let string = from_latin1(engine.scope(), bytes);
    let string = from_str(string);
    engine.roots.pinned.borrow_mut().push(string);
    string
}

pub(crate) unsafe fn JS_GetEmptyString(cx: *mut root::JSContext) -> *mut root::JSString {
    from_str(Cx::from_raw(cx).scope().context.empty)
}

pub(crate) unsafe fn JS_GetStringLength(str_: *mut root::JSString) -> usize {
    to_str(str_).get().utf16_len()
}

/// Whether the string is handed out as Latin-1: the engine keeps ASCII and UTF-16.
pub(crate) unsafe fn JS_DeprecatedStringHasLatin1Chars(str_: *mut root::JSString) -> bool {
    to_str(str_).get().unit_ascii()
}

pub(crate) unsafe fn JS_GetLatin1StringCharsAndLength(
    _: *mut root::JSContext,
    _: *const root::JS::AutoRequireNoGC,
    str_: *mut root::JSString,
    length: *mut usize,
) -> *const root::JS::Latin1Char {
    let s = to_str(str_).get().as_str();
    *length = s.len();
    s.as_ptr()
}

/// The text of a string, which must stay alive meanwhile.
pub(crate) unsafe fn text_of<'a>(str_: *mut root::JSString) -> &'a str {
    &*std::ptr::from_ref(to_str(str_).get().as_str())
}

pub(crate) unsafe fn JS_GetTwoByteStringCharsAndLength(
    _: *mut root::JSContext,
    _: *const root::JS::AutoRequireNoGC,
    str_: *mut root::JSString,
    length: *mut usize,
) -> *const u16 {
    let units = to_str(str_).get().wide().expect("a string with two-byte characters");
    *length = units.len();
    units.as_ptr()
}

pub(crate) unsafe fn EncodeStringToUTF8(
    _: *mut root::JSContext,
    str_: root::JS::HandleString,
    cb: crate::glue::EncodedStringCallback,
) {
    let s = std::ffi::CString::new(String::from_utf16_lossy(&to_str(*str_.ptr).get().units().to_vec()))
        .unwrap_or_default();
    cb(s.as_ptr());
}

pub(crate) unsafe fn JS_IndexToId(
    cx: *mut root::JSContext,
    index: u32,
    id: root::JS::MutableHandleId,
) -> bool {
    *id.ptr = match i32::try_from(index) {
        Ok(i) => IntId(i),
        Err(_) => string_id(Cx::from_raw(cx).scope().string(&index.to_string())),
    };
    true
}

pub(crate) unsafe fn JS_IdToValue(
    cx: *mut root::JSContext,
    id: root::jsid,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    *vp.ptr = if id.is_int() {
        crate::sys::jsval::Int32Value(id.to_int())
    } else {
        from_value(to_key(Cx::from_raw(cx).scope(), id).into())
    };
    true
}

pub(crate) unsafe fn JS_ValueToId(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    idp: root::JS::MutableHandleId,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().to_property_key(to_value(*v.ptr));
    cx.checked(r).map(|k| *idp.ptr = from_key(k)).is_some()
}

pub(crate) unsafe fn GetWellKnownSymbol(
    cx: *mut root::JSContext,
    which: root::JS::SymbolCode,
) -> *mut root::JS::Symbol {
    use root::JS::SymbolCode as C;
    let s = &Cx::from_raw(cx).scope().context.get().symbols;
    from_symbol(match which {
        C::isConcatSpreadable => s.is_concat_spreadable,
        C::iterator => s.iterator,
        C::match_ => s.match_,
        C::replace => s.replace,
        C::search => s.search,
        C::species => s.species,
        C::hasInstance => s.has_instance,
        C::split => s.split,
        C::toPrimitive => s.to_primitive,
        C::toStringTag => s.to_string_tag,
        C::unscopables => s.unscopables,
        C::asyncIterator => s.async_iterator,
        C::matchAll => s.match_all,
        which => panic!("well-known symbol {which:?} is not implemented"),
    })
}

pub(crate) unsafe fn ToBooleanSlow(v: root::JS::HandleValue) -> bool {
    current().scope().to_boolean(to_value(*v.ptr))
}

pub(crate) unsafe fn ToStringSlow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
) -> *mut root::JSString {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().to_string(to_value(*v.ptr));
    cx.checked(r).map_or(ptr::null_mut(), from_str)
}

pub(crate) unsafe fn ToNumberSlow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    dp: *mut f64,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().to_number(to_value(*v.ptr));
    cx.checked(r).map(|n| *dp = n).is_some()
}

/// ECMAScript's modular conversion of a number to 64 bits; the narrower ones are its low bits.
fn modular(n: f64) -> u64 {
    if !n.is_finite() {
        return 0;
    }
    let bits = n.to_bits();
    let exponent = (bits >> 52 & 0x7FF) as i32 - 1075;
    let mantissa = bits & ((1 << 52) - 1) | 1 << 52;
    let magnitude = match exponent {
        e if e <= -53 => 0,
        e if e < 0 => mantissa >> -e,
        e if e < 64 => mantissa << e,
        _ => 0,
    };
    if n < 0.0 { magnitude.wrapping_neg() } else { magnitude }
}

unsafe fn to_integer(cx: *mut root::JSContext, v: root::JS::HandleValue) -> Option<u64> {
    let mut n = 0.0;
    ToNumberSlow(cx, v, &mut n).then(|| modular(n))
}

pub(crate) unsafe fn ToInt64Slow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    out: *mut i64,
) -> bool {
    to_integer(cx, v).map(|n| *out = n as i64).is_some()
}

pub(crate) unsafe fn ToUint64Slow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    out: *mut u64,
) -> bool {
    to_integer(cx, v).map(|n| *out = n as u64).is_some()
}

pub(crate) unsafe fn ToInt32Slow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    out: *mut i32,
) -> bool {
    to_integer(cx, v).map(|n| *out = n as i32).is_some()
}

pub(crate) unsafe fn ToUint32Slow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    out: *mut u32,
) -> bool {
    to_integer(cx, v).map(|n| *out = n as u32).is_some()
}

pub(crate) unsafe fn ToUint16Slow(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    out: *mut u16,
) -> bool {
    to_integer(cx, v).map(|n| *out = n as u16).is_some()
}

// Linear strings: every string here is one.

pub(crate) unsafe fn GetLinearStringLength(s: *mut root::JSLinearString) -> usize {
    to_str(s.cast()).get().units().len()
}

pub(crate) unsafe fn GetLinearStringCharAt(s: *mut root::JSLinearString, idx: usize) -> u16 {
    to_str(s.cast()).get().units().get(idx).expect("in the string")
}

pub(crate) unsafe fn AtomToLinearString(atom: *mut root::JSAtom) -> *mut root::JSLinearString {
    atom.cast()
}

fn array_index(text: &str) -> Option<u32> {
    // The largest number is a length, not an index.
    text.parse().ok().filter(|i: &u32| *i != u32::MAX && i.to_string() == text)
}

pub(crate) unsafe fn StringIsArrayIndex(
    str_: *const root::JSLinearString,
    indexp: *mut u32,
) -> bool {
    let text = String::from_utf16_lossy(&to_str(str_.cast_mut().cast()).get().units().to_vec());
    array_index(&text).map(|i| *indexp = i).is_some()
}

pub(crate) unsafe fn JS_IsIdentifier(
    _: *mut root::JSContext,
    str_: root::JS::HandleString,
    isIdentifier: *mut bool,
) -> bool {
    let s = String::from_utf16_lossy(&to_str(*str_.ptr).get().units().to_vec());
    let mut chars = s.chars();
    let starts = |c: char| c == '$' || c == '_' || c.is_alphabetic();
    *isIdentifier = chars.next().is_some_and(starts) && chars.all(|c| starts(c) || c.is_alphanumeric());
    true
}

/// The caller frees the bytes with `js_free`.
pub(crate) unsafe fn JS_EncodeStringToLatin1(
    _: *mut root::JSContext,
    str_: *mut root::JSString,
) -> root::JS::UniqueChars {
    let units = to_str(str_).get().units().to_vec();
    let bytes = libc::malloc(units.len() + 1).cast::<u8>();
    for (i, u) in units.iter().enumerate() {
        *bytes.add(i) = *u as u8;
    }
    *bytes.add(units.len()) = 0;
    bytes as root::JS::UniqueChars
}

// Ids.

pub(crate) unsafe fn RUST_INTERNED_STRING_TO_JSID(
    cx: *mut root::JSContext,
    str_: *mut root::JSString,
    id: root::JS::MutableHandleId,
) {
    *id.ptr = id_of(Cx::from_raw(cx), to_str(str_).get());
}

pub(crate) unsafe fn RUST_SYMBOL_TO_JSID(sym: *mut root::JS::Symbol, id: root::JS::MutableHandleId) {
    *id.ptr = crate::sys::jsid::SymbolId(sym);
}

pub(crate) unsafe fn RUST_JSID_IS_VOID(id: root::JS::HandleId) -> bool {
    (*id.ptr).is_void()
}

pub(crate) unsafe fn int_to_jsid(i: i32, id: root::JS::MutableHandleId) {
    *id.ptr = crate::sys::jsid::IntId(i);
}

pub(crate) unsafe fn JS_StringToId(
    cx: *mut root::JSContext,
    s: root::JS::HandleString,
    idp: root::JS::MutableHandleId,
) -> bool {
    let v = crate::sys::jsval::StringValue(&**s.ptr);
    JS_ValueToId(cx, handle(&v), idp)
}

pub(crate) unsafe fn StringIsArrayIndex1(str_: *const u16, length: u32, indexp: *mut u32) -> bool {
    let Ok(text) = String::from_utf16(builtin::units(str_, length as usize)) else { return false };
    array_index(&text).map(|i| *indexp = i).is_some()
}

pub(crate) unsafe fn JS_NewStringCopyZ(
    cx: *mut root::JSContext,
    s: *const c_char,
) -> *mut root::JSString {
    JS_NewStringCopyN(cx, s, libc::strlen(s))
}

pub(crate) unsafe fn JS_ConcatStrings(
    cx: *mut root::JSContext,
    left: root::JS::Handle<*mut root::JSString>,
    right: root::JS::Handle<*mut root::JSString>,
) -> *mut root::JSString {
    let mut all = to_str(*left.ptr).get().units().to_vec();
    all.extend(to_str(*right.ptr).get().units().to_vec());
    from_str(Cx::from_raw(cx).scope().string_units(&all))
}

pub(crate) unsafe fn JS_StringEqualsAscii(
    _: *mut root::JSContext,
    str_: *mut root::JSString,
    asciiBytes: *const c_char,
    match_: *mut bool,
) -> bool {
    let wanted = CStr::from_ptr(asciiBytes).to_bytes();
    *match_ = to_str(str_).get().units().to_vec().iter().copied().eq(wanted.iter().map(|b| u16::from(*b)));
    true
}

/// Writes as much of the string as fits, a byte for each code unit, and no end mark.
pub(crate) unsafe fn JS_EncodeStringToBuffer(
    _: *mut root::JSContext,
    str_: *mut root::JSString,
    buffer: *mut c_char,
    length: usize,
) -> bool {
    for (i, unit) in to_str(str_).get().units().to_vec().into_iter().take(length).enumerate() {
        *buffer.add(i) = unit as c_char;
    }
    true
}

pub(crate) unsafe fn JS_malloc(_: *mut root::JSContext, nbytes: usize) -> *mut c_void {
    libc::malloc(nbytes)
}
