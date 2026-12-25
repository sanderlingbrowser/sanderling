use alloc::vec::Vec;

use num_bigint::BigInt;
use num_traits::ToPrimitive;

use super::numbers::modulo_u32;
use crate::{ElementKind, Error, ErrorKind, JsObject, Key, ObjectKind, Scope, Value, ViewData};

const TWO_32: f64 = 4_294_967_296.0;

const F16_BIAS: i32 = 15;

const F16_MANTISSA: u32 = 10;

const F16_EXP_MAX: u16 = 0x1f;

#[derive(Clone, Debug)]
pub enum Element {
    Number(f64),
    BigInt(BigInt),
}

fn modulo(x: f64, bits: u32) -> u64 {
    #[expect(clippy::cast_possible_truncation, reason = "a number farther from zero than the limits becomes one of them, which the comparison finds")]
    let i = x as i64;
    if i.unsigned_abs() < i64::MAX.unsigned_abs() {
        return i.cast_unsigned() & ((1 << bits) - 1);
    }
    if !x.is_finite() {
        return 0;
    }
    let t = libm::trunc(x);
    let m = if bits == 32 { TWO_32 } else { f64::from(1u32 << bits) };
    let r = t - libm::floor(t / m) * m;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "already reduced modulo to [0, 2^bits)")]
    let r = r as u64;
    r
}

fn clamp_u8(x: f64) -> u8 {
    if x.is_nan() || x <= 0.0 {
        return 0;
    }
    if x >= 255.0 {
        return 255;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "already clamped to [0, 255]")]
    let r = libm::rint(x) as u8;
    r
}

pub fn f64_to_f16(x: f64) -> u16 {
    let bits = x.to_bits();
    let sign = u16::from(bits >> 63 != 0) << 15;
    if x.is_nan() {
        return sign | (F16_EXP_MAX << F16_MANTISSA) | 0x200;
    }
    let a = x.abs();
    if a == 0.0 {
        return sign;
    }
    if a >= 65520.0 {
        return sign | (F16_EXP_MAX << F16_MANTISSA);
    }
    let e = libm::floor(libm::log2(a));
    #[expect(clippy::cast_possible_truncation, reason = "the exponent is in [-1075, 16]")]
    let mut e = e as i32;
    if libm::ldexp(1.0, e) > a {
        e -= 1;
    } else if libm::ldexp(1.0, e + 1) <= a {
        e += 1;
    }
    let (unit_exp, normal) = if e < 1 - F16_BIAS { (-24, false) } else { (e - F16_MANTISSA.cast_signed(), true) };
    let scaled = libm::ldexp(a, -unit_exp);
    let mut m = libm::floor(scaled);
    let frac = scaled - m;
    if frac > 0.5 || (frac == 0.5 && m % 2.0 != 0.0) {
        m += 1.0;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the mantissa is at most 2^11")]
    let m = m as u32;
    if !normal {
        #[expect(clippy::cast_possible_truncation, reason = "at most 2^10")]
        return sign | m as u16;
    }
    let mut exp = e + F16_BIAS;
    let mut mant = m;
    if mant >= 1 << (F16_MANTISSA + 1) {
        mant >>= 1;
        exp += 1;
    }
    if exp >= i32::from(F16_EXP_MAX) {
        return sign | (F16_EXP_MAX << F16_MANTISSA);
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "exponent in [1, 30], mantissa 10 bits")]
    let r = sign | ((exp as u16) << F16_MANTISSA) | ((mant & ((1 << F16_MANTISSA) - 1)) as u16);
    r
}

pub fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (h >> F16_MANTISSA) & F16_EXP_MAX;
    let mant = f64::from(h & ((1 << F16_MANTISSA) - 1));
    match exp {
        0 => sign * libm::ldexp(mant, -24),
        F16_EXP_MAX if mant == 0.0 => sign * f64::INFINITY,
        F16_EXP_MAX => f64::NAN,
        _ => sign * libm::ldexp(1024.0 + mant, i32::from(exp) - F16_BIAS - 10),
    }
}

impl ElementKind {
    pub fn encode(self, v: &Element) -> Vec<u8> {
        let mut out = [0; 8];
        let n = self.encode_into(v, &mut out);
        out[..n].to_vec()
    }

    pub(crate) fn encode_into(self, v: &Element, out: &mut [u8; 8]) -> usize {
        let n = self.size();
        match (self, v) {
            (ElementKind::BigInt64 | ElementKind::BigUint64, Element::BigInt(b)) => {
                let w = Scope::wrap_bigint(b, 64, false);
                *out = w.to_u64().unwrap_or(0).to_le_bytes();
            }
            (_, Element::Number(x)) => {
                let x = *x;
                match self {
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int8 | ElementKind::Uint8 => out[0] = modulo(x, 8) as u8,
                    ElementKind::Uint8Clamped => out[0] = clamp_u8(x),
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int16 | ElementKind::Uint16 => out[..2].copy_from_slice(&(modulo(x, 16) as u16).to_le_bytes()),
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int32 | ElementKind::Uint32 => out[..4].copy_from_slice(&(modulo(x, 32) as u32).to_le_bytes()),
                    ElementKind::Float16 => out[..2].copy_from_slice(&f64_to_f16(x).to_le_bytes()),
                    #[expect(clippy::cast_possible_truncation, reason = "Float32 is meant to round")]
                    ElementKind::Float32 => out[..4].copy_from_slice(&(x as f32).to_le_bytes()),
                    ElementKind::Float64 => *out = x.to_le_bytes(),
                    ElementKind::BigInt64 | ElementKind::BigUint64 => *out = [0; 8],
                }
            }
            (_, Element::BigInt(_)) => out[..n].fill(0),
        }
        n
    }

    /// The number in `b`, for all kinds of array but the rare ones. Machine code reads elements by itself only where this finds a number.
    #[inline]
    fn decode_number(self, b: &[u8]) -> Option<f64> {
        Some(match self {
            ElementKind::Int8 => f64::from(b[0].cast_signed()),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => f64::from(b[0]),
            ElementKind::Int16 => f64::from(i16::from_le_bytes(b.try_into().ok()?)),
            ElementKind::Uint16 => f64::from(u16::from_le_bytes(b.try_into().ok()?)),
            ElementKind::Int32 => f64::from(i32::from_le_bytes(b.try_into().ok()?)),
            ElementKind::Uint32 => f64::from(u32::from_le_bytes(b.try_into().ok()?)),
            ElementKind::Float32 => f64::from(f32::from_le_bytes(b.try_into().ok()?)),
            ElementKind::Float64 => f64::from_le_bytes(b.try_into().ok()?),
            _ => return None,
        })
    }

    pub fn decode(self, b: &[u8]) -> Element {
        let arr = |n: usize| {
            let mut x = [0u8; 8];
            x[..n].copy_from_slice(&b[..n]);
            x
        };
        match self {
            ElementKind::Int8 => Element::Number(f64::from(i8::from_le_bytes([b[0]]))),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => Element::Number(f64::from(b[0])),
            ElementKind::Int16 => Element::Number(f64::from(i16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Uint16 => Element::Number(f64::from(u16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Int32 => Element::Number(f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Uint32 => Element::Number(f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Float16 => Element::Number(f16_to_f64(u16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Float32 => Element::Number(f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Float64 => Element::Number(f64::from_le_bytes(arr(8))),
            ElementKind::BigInt64 => Element::BigInt(BigInt::from(i64::from_le_bytes(arr(8)))),
            ElementKind::BigUint64 => Element::BigInt(BigInt::from(u64::from_le_bytes(arr(8)))),
        }
    }
}

pub(crate) fn canonical_numeric(key: &str) -> Option<f64> {
    if key == "-0" {
        return Some(-0.0);
    }
    let first = key.as_bytes().first()?;
    if !(first.is_ascii_digit() || *first == b'-' || key == "Infinity" || key == "NaN") {
        return None;
    }
    let n = crate::parse_number(key);
    (ryu_js::Buffer::new().format(n) == key).then_some(n)
}

impl<'scope> Scope<'scope, '_> {
    pub fn buffer_is_immutable(buffer: JsObject<'scope>) -> bool {
        // SAFETY: nothing else runs before the reference is gone, and no caller holds a borrow of a buffer that it writes to.
        matches!(unsafe { buffer.get().peek_kind() }, Some(ObjectKind::ArrayBuffer(b)) if b.is_immutable())
    }

    pub fn require_mutable_buffer(&self, buffer: JsObject<'scope>) -> Result<(), Error> {
        if Self::buffer_is_immutable(buffer) {
            return Err(self.throw(ErrorKind::Type, "Cannot write to an immutable ArrayBuffer"));
        }
        Ok(())
    }

    pub fn buffer_len(buffer: JsObject<'scope>) -> Option<usize> {
        // SAFETY: as in `buffer_is_immutable`.
        match unsafe { buffer.get().peek_kind() } {
            Some(ObjectKind::ArrayBuffer(b)) => b.bytes().map(crate::Backing::len),
            _ => None,
        }
    }

    pub fn view_length(view: &ViewData<'scope>, size: usize) -> Option<usize> {
        Self::length_in(view, size, Self::buffer_len(view.buffer)?)
    }

    #[inline]
    fn length_in(view: &ViewData<'scope>, size: usize, len: usize) -> Option<usize> {
        if view.offset > len {
            return None;
        }
        match view.length {
            Some(n) => (view.offset + n * size <= len).then_some(n),
            None => Some((len - view.offset) / size),
        }
    }

    #[inline]
    fn index_in(view: &ViewData<'scope>, size: usize, len: usize, i: f64) -> Option<usize> {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "converted back and checked for equality")]
        let n = i as usize;
        #[expect(clippy::cast_precision_loss, reason = "one that is not exact is far beyond the length of any array")]
        let exact = n as f64 == i && !(n == 0 && i.is_sign_negative());
        (exact && n < Self::length_in(view, size, len)?).then_some(n)
    }

    #[inline]
    pub fn typed_array(o: JsObject<'scope>) -> Option<(ElementKind, ViewData<'scope>)> {
        if o.is_plain() {
            return None;
        }
        // SAFETY: nothing else runs before the reference is gone, and no caller holds a borrow of a typed array that it writes to.
        match unsafe { o.get().peek_kind() } {
            Some(ObjectKind::TypedArray(k, v)) => Some((*k, *v)),
            _ => None,
        }
    }

    /// Stores the `count` numbers that `number` gives as the elements from `first` on. False, and nothing changed, if there is no room for them, or
    /// they cannot be stored.
    pub fn typed_store_numbers(&self, k: ElementKind, view: &ViewData<'scope>, first: usize, count: usize, number: impl Fn(usize) -> f64) -> bool {
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return false };
        let Some(bytes) = b.bytes_mut() else { return false };
        let from = view.offset + first * k.size();
        let Some(to) = bytes.get_mut(from..from + count * k.size()) else { return false };
        macro_rules! store {
            ($size:literal, $x:ident => $e:expr) => {
                for (i, to) in to.as_chunks_mut::<$size>().0.iter_mut().enumerate() {
                    let $x = number(i);
                    *to = $e;
                }
            };
        }
        #[expect(clippy::cast_possible_truncation, reason = "a store keeps the low bits, and Float32 is meant to round")]
        match k {
            ElementKind::Int8 | ElementKind::Uint8 => store!(1, x => [modulo_u32(x) as u8]),
            ElementKind::Uint8Clamped => store!(1, x => [clamp_u8(x)]),
            ElementKind::Int16 | ElementKind::Uint16 => store!(2, x => (modulo_u32(x) as u16).to_le_bytes()),
            ElementKind::Int32 | ElementKind::Uint32 => store!(4, x => modulo_u32(x).to_le_bytes()),
            ElementKind::Float16 => store!(2, x => f64_to_f16(x).to_le_bytes()),
            ElementKind::Float32 => store!(4, x => (x as f32).to_le_bytes()),
            ElementKind::Float64 => store!(8, x => x.to_le_bytes()),
            ElementKind::BigInt64 | ElementKind::BigUint64 => return false,
        }
        true
    }

    /// Adds the `count` elements from `first` on to `out`. False, and nothing changed, if they are not all there, or are no numbers.
    pub fn typed_load_numbers(k: ElementKind, view: &ViewData<'scope>, first: usize, count: usize, out: &mut Vec<f64>) -> bool {
        // SAFETY: as in `buffer_is_immutable`.
        let Some(ObjectKind::ArrayBuffer(b)) = (unsafe { view.buffer.get().peek_kind() }) else { return false };
        let from = view.offset + first * k.size();
        let Some(bytes) = b.bytes().and_then(|b| b.get(from..from + count * k.size())) else { return false };
        macro_rules! load {
            ($size:literal, $e:ident => $x:expr) => {
                out.extend(bytes.as_chunks::<$size>().0.iter().map(|&$e| $x))
            };
        }
        match k {
            ElementKind::Int8 => load!(1, e => f64::from(i8::from_le_bytes(e))),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => load!(1, e => f64::from(e[0])),
            ElementKind::Int16 => load!(2, e => f64::from(i16::from_le_bytes(e))),
            ElementKind::Uint16 => load!(2, e => f64::from(u16::from_le_bytes(e))),
            ElementKind::Int32 => load!(4, e => f64::from(i32::from_le_bytes(e))),
            ElementKind::Uint32 => load!(4, e => f64::from(u32::from_le_bytes(e))),
            ElementKind::Float16 => load!(2, e => f16_to_f64(u16::from_le_bytes(e))),
            ElementKind::Float32 => load!(4, e => f64::from(f32::from_le_bytes(e))),
            ElementKind::Float64 => load!(8, e => f64::from_le_bytes(e)),
            ElementKind::BigInt64 | ElementKind::BigUint64 => return false,
        }
        true
    }

    /// Stores the elements of the array `from` as those from `first` on, if they are all numbers and lie next to one another: then doing so one
    /// after the other would run no code. False, and nothing changed, if not.
    pub fn typed_store_elements(&self, k: ElementKind, view: &ViewData<'scope>, first: usize, from: JsObject<'scope>) -> bool {
        let elements = from.elements();
        let count = elements.len();
        if !from.is_array() || from.sparse_length() != 0 || k.is_bigint() {
            return false;
        }
        let mut at = 0;
        while at < count {
            let piece = elements.piece(at);
            if piece.is_empty() || !piece.iter().all(|v| v.get().is_number()) {
                return false;
            }
            at += piece.len();
        }
        // All or nothing: room for the whole first.
        if !Self::view_length(view, k.size()).is_some_and(|len| first + count <= len) {
            return false;
        }
        let mut at = 0;
        while at < count {
            let piece = elements.piece(at);
            if !self.typed_store_numbers(k, view, first + at, piece.len(), |i| piece[i].get().as_number().unwrap_or(f64::NAN)) {
                return false;
            }
            at += piece.len();
        }
        true
    }

    /// What `DataView.prototype.get…` gives for the common arguments: a number from a place that is there.
    #[inline]
    pub fn view_number(o: JsObject<'scope>, k: ElementKind, at: f64, little: bool) -> Option<f64> {
        // SAFETY: as in `buffer_is_immutable`.
        let Some(ObjectKind::DataView(view)) = (unsafe { o.get().peek_kind() }) else { return None };
        // SAFETY: as above.
        let Some(ObjectKind::ArrayBuffer(b)) = (unsafe { view.buffer.get().peek_kind() }) else { return None };
        let bytes = b.bytes()?;
        let from = Self::place_in(view, k.size(), bytes.len(), at)?;
        let mut e = [0; 8];
        let e = &mut e[..k.size()];
        e.copy_from_slice(bytes.get(from..from + k.size())?);
        if !little {
            e.reverse();
        }
        match k.decode(e) {
            Element::Number(x) => Some(x),
            Element::BigInt(_) => None,
        }
    }

    /// Does what `DataView.prototype.set…` does for the common arguments, a number and a place that is there. False if it did not.
    #[inline]
    pub fn view_set_number(&self, o: JsObject<'scope>, k: ElementKind, at: f64, x: f64, little: bool) -> bool {
        // SAFETY: as in `buffer_is_immutable`; the view itself is not written to.
        let Some(ObjectKind::DataView(view)) = (unsafe { o.get().peek_kind() }) else { return false };
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return false };
        let Some(bytes) = b.bytes_mut().filter(|_| !k.is_bigint()) else { return false };
        let Some(from) = Self::place_in(view, k.size(), bytes.len(), at) else { return false };
        let Some(to) = bytes.get_mut(from..from + k.size()) else { return false };
        let mut e = [0; 8];
        k.encode_into(&Element::Number(x), &mut e);
        let e = &mut e[..k.size()];
        if !little {
            e.reverse();
        }
        to.copy_from_slice(e);
        true
    }

    /// Where in a buffer of `len` bytes the `size` bytes at `at` of a `DataView` are, if they are there and `at` is a whole number.
    #[inline]
    fn place_in(view: &ViewData<'scope>, size: usize, len: usize, at: f64) -> Option<usize> {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "converted back and checked for equality")]
        let n = at as u32;
        let room = Self::length_in(view, 1, len)?;
        (f64::from(n) == at && n as usize + size <= room).then_some(view.offset + n as usize)
    }

    fn valid_index(o: JsObject<'scope>, i: f64) -> Option<usize> {
        let (k, v) = Self::typed_array(o)?;
        Self::index_in(&v, k.size(), Self::buffer_len(v.buffer)?, i)
    }

    pub fn element_value(&self, e: Element) -> Value<'scope> {
        match e {
            Element::Number(x) => x.into(),
            Element::BigInt(b) => self.bigint(b),
        }
    }

    pub fn typed_get(&self, o: JsObject<'scope>, i: f64) -> Option<Value<'scope>> {
        let (k, v) = Self::typed_array(o)?;
        self.typed_load(k, &v, i)
    }

    /// The element `i` of an array of numbers.
    #[inline]
    pub fn typed_number(o: JsObject<'scope>, i: f64) -> Option<f64> {
        if o.is_plain() {
            return None;
        }
        // SAFETY: nothing else runs before the references are gone, and no caller holds a borrow of a typed array or its buffer.
        let Some(ObjectKind::TypedArray(k, view)) = (unsafe { o.get().peek_kind() }) else { return None };
        // SAFETY: as above.
        let Some(ObjectKind::ArrayBuffer(b)) = (unsafe { view.buffer.get().peek_kind() }) else { return None };
        let bytes = b.bytes()?;
        let at = view.offset + Self::index_in(view, k.size(), bytes.len(), i + 0.0)? * k.size();
        k.decode_number(bytes.get(at..at + k.size())?)
    }

    /// Stores a number in an array of numbers. False if that takes more than this can do.
    #[inline]
    pub fn typed_set_number(&self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> bool {
        let (Some(o), Some(i), Some(x)) = (target.as_object(), key.as_number(), value.as_number()) else { return false };
        if o.is_plain() {
            return false;
        }
        // SAFETY: nothing else runs before the reference is gone, and the array itself is not written to.
        let Some(ObjectKind::TypedArray(k, view)) = (unsafe { o.get().peek_kind() }) else { return false };
        let size = k.size();
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return false };
        let Some(bytes) = b.bytes_mut() else { return false };
        let Some(n) = Self::index_in(view, size, bytes.len(), i + 0.0) else { return false };
        let at = view.offset + n * size;
        let Some(to) = bytes.get_mut(at..at + size) else { return false };
        #[expect(clippy::cast_possible_truncation, reason = "a store keeps the low bits")]
        match k {
            ElementKind::Uint8 => to[0] = modulo_u32(x) as u8,
            ElementKind::Uint16 => to.copy_from_slice(&(modulo_u32(x) as u16).to_le_bytes()),
            ElementKind::Int32 | ElementKind::Uint32 => to.copy_from_slice(&modulo_u32(x).to_le_bytes()),
            ElementKind::Float64 => to.copy_from_slice(&x.to_le_bytes()),
            _ if k.is_bigint() => return false,
            _ => {
                let mut e = [0; 8];
                let size = k.encode_into(&Element::Number(x), &mut e);
                to.copy_from_slice(&e[..size]);
            }
        }
        true
    }

    pub(crate) fn typed_load(&self, k: ElementKind, view: &ViewData<'scope>, i: f64) -> Option<Value<'scope>> {
        let e = {
            let buffer = view.buffer.borrow();
            let ObjectKind::ArrayBuffer(b) = &buffer.kind else { return None };
            let bytes = b.bytes()?;
            let at = view.offset + Self::index_in(view, k.size(), bytes.len(), i)? * k.size();
            k.decode(bytes.get(at..at + k.size())?)
        };
        Some(self.element_value(e))
    }

    pub(crate) fn typed_store_number(&self, k: ElementKind, view: &ViewData<'scope>, i: f64, x: f64) -> bool {
        debug_assert!(!k.is_bigint(), "a Number goes into a typed array of numbers");
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return true };
        if b.is_immutable() {
            return false;
        }
        let Some(bytes) = b.bytes_mut() else { return true };
        if let Some(n) = Self::index_in(view, k.size(), bytes.len(), i) {
            let mut e = [0; 8];
            let size = k.encode_into(&Element::Number(x), &mut e);
            let at = view.offset + n * k.size();
            if let Some(dst) = bytes.get_mut(at..at + size) {
                dst.copy_from_slice(&e[..size]);
            }
        }
        true
    }

    pub fn read_raw(buffer: JsObject<'scope>, at: usize, k: ElementKind) -> Option<Element> {
        match &buffer.borrow().kind {
            ObjectKind::ArrayBuffer(b) => b.bytes().and_then(|bytes| bytes.get(at..at + k.size())).map(|s| k.decode(s)),
            _ => None,
        }
    }

    pub fn write_raw(&self, buffer: JsObject<'scope>, at: usize, k: ElementKind, e: &Element) {
        let mut bytes = [0; 8];
        let n = k.encode_into(e, &mut bytes);
        if let ObjectKind::ArrayBuffer(b) = &mut buffer.borrow_mut(self.mc).kind
            && let Some(dst) = b.bytes_mut().and_then(|x| x.get_mut(at..at + n))
        {
            dst.copy_from_slice(&bytes[..n]);
        }
    }

    pub fn to_element(&mut self, k: ElementKind, v: Value<'scope>) -> Result<Element, Error> {
        if k.is_bigint() { Ok(Element::BigInt(self.to_bigint(v)?)) } else { Ok(Element::Number(self.to_number(v)?)) }
    }

    pub fn typed_set(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        let Some((k, view)) = Self::typed_array(o) else { return Ok(()) };
        self.require_mutable_buffer(view.buffer)?;
        let e = self.to_element(k, v)?;
        if let Some(n) = Self::valid_index(o, i)
            && let Some((k, view)) = Self::typed_array(o)
        {
            self.write_raw(view.buffer, view.offset + n * k.size(), k, &e);
        }
        Ok(())
    }

    pub(crate) fn typed_is_immutable(o: JsObject<'scope>) -> bool {
        Self::typed_array(o).is_some_and(|(_, view)| Self::buffer_is_immutable(view.buffer))
    }

    pub(crate) fn typed_numeric(o: JsObject<'scope>, key: Key<'_, 'scope>) -> Option<f64> {
        let Key::Str(k) = key else { return None };
        if o.is_plain() || !matches!(o.borrow().kind, ObjectKind::TypedArray(..)) {
            return None;
        }
        canonical_numeric(k)
    }

    pub(crate) fn typed_has(o: JsObject<'scope>, i: f64) -> bool {
        Self::valid_index(o, i).is_some()
    }
}
