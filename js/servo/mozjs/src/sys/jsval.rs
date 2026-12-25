/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this file,
 * You can obtain one at http://mozilla.org/MPL/2.0/. */

#![allow(non_camel_case_types)]
#![allow(non_snake_case)]

use crate::sys::jsapi::JSContext;
use crate::sys::jsapi::JSObject;
use crate::sys::jsapi::JSString;
use crate::sys::jsapi::JS::BigInt;
use crate::sys::jsapi::JS::Symbol;
use crate::sys::jsapi::JS::TraceKind;
use crate::sys::jsapi::JS::Value;

use j8framework::ValueTag;

use libc::c_void;
use std::default::Default;

pub type JSVal = Value;

/// `JS::Value` has the engine's own representation (`j8framework::Value`), so that values cross
/// without conversion: numbers are doubles, everything else has its tag in the top 16 bits.
const TAG_SHIFT: u32 = 48;
const BOXED: u64 = 0xFFF0_0000_0000_0000;
const PAYLOAD: u64 = (1 << TAG_SHIFT) - 1;
const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;

const fn boxed(tag: u8, payload: u64) -> JSVal {
    JSVal { asBits_: BOXED | ((tag as u64 + 1) << TAG_SHIFT) | payload }
}

const UNDEFINED: u8 = ValueTag::UNDEFINED;
const NULL: u8 = ValueTag::NULL;
const BOOLEAN: u8 = ValueTag::BOOL;
/// The engine's "uninitialized", which scripts never see; the payload is the `JSWhyMagic`.
const MAGIC: u8 = ValueTag::UNINIT;
const STRING: u8 = ValueTag::STRING;
const SYMBOL: u8 = ValueTag::SYMBOL;
const BIGINT: u8 = ValueTag::BIGINT;
const OBJECT: u8 = ValueTag::OBJECT;

pub(crate) const UNDEFINED_VALUE: JSVal = boxed(UNDEFINED, 0);
pub(crate) const NULL_VALUE: JSVal = boxed(NULL, 0);
pub(crate) const TRUE_VALUE: JSVal = boxed(BOOLEAN, 1);
pub(crate) const FALSE_VALUE: JSVal = boxed(BOOLEAN, 0);

#[inline(always)]
fn pointer(tag: u8, p: *const c_void) -> JSVal {
    let bits = p as usize as u64;
    assert!(bits <= PAYLOAD, "pointer beyond 48 bits");
    boxed(tag, bits)
}

#[inline(always)]
pub fn NullValue() -> JSVal {
    NULL_VALUE
}

#[inline(always)]
pub fn UndefinedValue() -> JSVal {
    UNDEFINED_VALUE
}

#[inline(always)]
pub fn Int32Value(i: i32) -> JSVal {
    DoubleValue(i as f64)
}

#[inline(always)]
pub fn DoubleValue(f: f64) -> JSVal {
    JSVal { asBits_: if f.is_nan() { CANONICAL_NAN } else { f.to_bits() } }
}

#[inline(always)]
pub fn UInt32Value(ui: u32) -> JSVal {
    DoubleValue(ui as f64)
}

#[inline(always)]
pub fn StringValue(s: &JSString) -> JSVal {
    pointer(STRING, s as *const JSString as *const c_void)
}

#[inline(always)]
pub fn BooleanValue(b: bool) -> JSVal {
    boxed(BOOLEAN, b as u64)
}

#[inline(always)]
pub fn ObjectValue(o: *mut JSObject) -> JSVal {
    assert!(!o.is_null());
    pointer(OBJECT, o as *const c_void)
}

#[inline(always)]
pub fn ObjectOrNullValue(o: *mut JSObject) -> JSVal {
    if o.is_null() {
        NullValue()
    } else {
        ObjectValue(o)
    }
}

#[inline(always)]
pub fn SymbolValue(s: &Symbol) -> JSVal {
    pointer(SYMBOL, s as *const Symbol as *const c_void)
}

#[inline(always)]
pub fn BigIntValue(s: &BigInt) -> JSVal {
    pointer(BIGINT, s as *const BigInt as *const c_void)
}

pub(crate) const fn MagicValue(why: u32) -> JSVal {
    boxed(MAGIC, why as u64)
}

/// As in SpiderMonkey, a private is a double to the engine: a pointer's bits are a denormal.
#[inline(always)]
pub fn PrivateValue(o: *const c_void) -> JSVal {
    let bits = o as usize as u64;
    assert!(bits <= PAYLOAD);
    JSVal { asBits_: bits }
}

impl JSVal {
    #[inline(always)]
    fn asBits(&self) -> u64 {
        self.asBits_
    }

    #[inline(always)]
    fn is(&self, tag: u8) -> bool {
        self.asBits() >> TAG_SHIFT == boxed(tag, 0).asBits_ >> TAG_SHIFT
    }

    #[inline(always)]
    fn payload(&self) -> *mut c_void {
        (self.asBits() & PAYLOAD) as usize as *mut c_void
    }

    #[inline(always)]
    pub fn is_undefined(&self) -> bool {
        self.is(UNDEFINED)
    }

    #[inline(always)]
    pub fn is_null(&self) -> bool {
        self.is(NULL)
    }

    #[inline(always)]
    pub fn is_null_or_undefined(&self) -> bool {
        self.is_null() || self.is_undefined()
    }

    #[inline(always)]
    pub fn is_boolean(&self) -> bool {
        self.is(BOOLEAN)
    }

    /// Whether the number is one that SpiderMonkey keeps as an int32.
    #[inline(always)]
    pub fn is_int32(&self) -> bool {
        self.is_number() && {
            let f = f64::from_bits(self.asBits());
            (f as i32 as f64).to_bits() == self.asBits()
        }
    }

    #[inline(always)]
    pub fn is_double(&self) -> bool {
        self.is_number() && !self.is_int32()
    }

    #[inline(always)]
    pub fn is_number(&self) -> bool {
        self.asBits() < UNDEFINED_VALUE.asBits_
    }

    #[inline(always)]
    pub fn is_primitive(&self) -> bool {
        !self.is_object()
    }

    #[inline(always)]
    pub fn is_string(&self) -> bool {
        self.is(STRING)
    }

    #[inline(always)]
    pub fn is_object(&self) -> bool {
        self.is(OBJECT)
    }

    #[inline(always)]
    pub fn is_object_or_null(&self) -> bool {
        self.is_object() || self.is_null()
    }

    #[inline(always)]
    pub fn is_magic(&self) -> bool {
        self.is(MAGIC)
    }

    #[inline(always)]
    pub fn is_symbol(&self) -> bool {
        self.is(SYMBOL)
    }

    #[inline(always)]
    pub fn is_bigint(&self) -> bool {
        self.is(BIGINT)
    }

    #[inline(always)]
    pub fn is_gcthing(&self) -> bool {
        self.is_markable() || self.is_null()
    }

    #[inline(always)]
    pub fn to_boolean(&self) -> bool {
        assert!(self.is_boolean());
        self.asBits() & PAYLOAD != 0
    }

    #[inline(always)]
    pub fn to_int32(&self) -> i32 {
        assert!(self.is_int32());
        f64::from_bits(self.asBits()) as i32
    }

    #[inline(always)]
    pub fn to_double(&self) -> f64 {
        self.to_number()
    }

    #[inline(always)]
    pub fn to_number(&self) -> f64 {
        assert!(self.is_number());
        f64::from_bits(self.asBits())
    }

    #[inline(always)]
    pub fn to_string(&self) -> *mut JSString {
        assert!(self.is_string());
        self.payload() as *mut JSString
    }

    #[inline(always)]
    pub fn to_object(&self) -> *mut JSObject {
        assert!(self.is_object());
        self.payload() as *mut JSObject
    }

    #[inline(always)]
    pub fn to_object_or_null(&self) -> *mut JSObject {
        assert!(self.is_object_or_null());
        self.payload() as *mut JSObject
    }

    #[inline(always)]
    pub fn to_symbol(&self) -> *mut Symbol {
        assert!(self.is_symbol());
        self.payload() as *mut Symbol
    }

    #[inline(always)]
    pub fn to_bigint(&self) -> *mut BigInt {
        assert!(self.is_bigint());
        self.payload() as *mut BigInt
    }

    #[inline(always)]
    pub fn to_private(&self) -> *const c_void {
        assert!(self.asBits() <= PAYLOAD);
        self.payload()
    }

    #[inline(always)]
    pub fn to_gcthing(&self) -> *mut c_void {
        assert!(self.is_gcthing());
        self.payload()
    }

    #[inline(always)]
    pub fn is_markable(&self) -> bool {
        self.is_object() || self.is_string() || self.is_symbol() || self.is_bigint()
    }

    #[inline(always)]
    pub fn trace_kind(&self) -> TraceKind {
        assert!(self.is_markable());
        if self.is_object() {
            TraceKind::Object
        } else if self.is_string() {
            TraceKind::String
        } else if self.is_symbol() {
            TraceKind::Symbol
        } else {
            TraceKind::BigInt
        }
    }
}

impl Default for JSVal {
    fn default() -> JSVal {
        UndefinedValue()
    }
}

#[inline(always)]
pub unsafe fn JS_ARGV(_cx: *mut JSContext, vp: *mut JSVal) -> *mut JSVal {
    vp.offset(2)
}

#[inline(always)]
pub unsafe fn JS_CALLEE(_cx: *mut JSContext, vp: *mut JSVal) -> JSVal {
    *vp
}
