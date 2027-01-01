//! Type conversion (ECMA-262 7.1) and `typeof`.

use super::errors::ErrorKind;
use super::numbers::{MAX_SAFE_INTEGER, modulo_u32, parse_number};
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Error, JsObject, JsString, JsSymbol, ObjectData, ObjectKind, Scope, Value};
use alloc::format;
use num_traits::Zero;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hint {
    Default,
    Number,
    String,
}

impl<'scope> Scope<'scope, '_> {
    pub fn is_callable(&self, v: Value<'scope>) -> bool {
        match v.as_object() {
            Some(o) => o.is_callable(),
            None => self.document_all(v).is_some_and(|o| o.is_callable()),
        }
    }

    #[inline]
    pub fn to_boolean(&self, v: Value<'scope>) -> bool {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Null | ValueKind::Uninit => false,
            ValueKind::Bool(b) => b,
            ValueKind::Number(x) => !(x == 0.0 || x.is_nan()),
            ValueKind::String(s) => s.byte_len() != 0,
            ValueKind::BigInt(b) => !b.0.is_zero(),
            ValueKind::Symbol(_) | ValueKind::Object(_) => true,
        }
    }

    pub fn to_primitive(&mut self, v: Value<'scope>, hint: Hint) -> Result<Value<'scope>, Error> {
        if v.as_object().is_none() {
            return Ok(v);
        }
        let exotic = self.get_symbol(v, self.context.symbols.to_primitive, v)?;
        // That of dates does for a number what is done without one.
        let of_dates = hint == Hint::Number && exotic.as_object().zip(*self.context.date_primitive.get()).is_some_and(|(f, known)| ScopeLocal::ptr_eq(f, known));
        if !exotic.is_nullish() && !of_dates {
            let h = self.string(match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            });
            let r = self.call(exotic, v, &[h.into()])?;
            if r.as_object().is_some() {
                return Err(self.throw(ErrorKind::Type, "Cannot convert object to primitive value"));
            }
            return Ok(r);
        }
        let order = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for name in order {
            let f = self.get_named(v, name)?;
            if self.is_callable(f) {
                let quick = f.as_object().and_then(|f| f.native()).and_then(|native| native.quick);
                let r = match quick.and_then(|quick| quick(self, v, &[])) {
                    Some(r) => r,
                    None => self.call(f, v, &[])?,
                };
                if r.as_object().is_none() {
                    return Ok(r);
                }
            }
        }
        Err(self.throw(ErrorKind::Type, "Cannot convert object to primitive value"))
    }

    pub fn to_number(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        Ok(match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => f64::NAN,
            ValueKind::Null => 0.0,
            ValueKind::Bool(b) => f64::from(u8::from(b)),
            ValueKind::Number(x) => x,
            ValueKind::String(s) => parse_number(&s),
            ValueKind::Symbol(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a Symbol value to a number")),
            ValueKind::BigInt(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a BigInt value to a number")),
            ValueKind::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                return self.to_number(p);
            }
        })
    }

    pub fn to_int32(&mut self, v: Value<'scope>) -> Result<i32, Error> {
        Ok(modulo_u32(self.to_number(v)?).cast_signed())
    }

    pub fn to_uint32(&mut self, v: Value<'scope>) -> Result<u32, Error> {
        Ok(modulo_u32(self.to_number(v)?))
    }

    pub fn to_string(&mut self, v: Value<'scope>) -> Result<JsString<'scope>, Error> {
        Ok(match v.kind() {
            ValueKind::String(s) => s,
            // Sanderling: use pre-allocated primitive string singletons instead of probing `KnownShapes::texts`.
            ValueKind::Undefined | ValueKind::Uninit => self.context.type_names[0],
            ValueKind::Null => self.context.null_str,
            ValueKind::Bool(true) => self.context.true_str,
            ValueKind::Bool(false) => self.context.false_str,
            ValueKind::Number(x) => self.number_string(x),
            ValueKind::Symbol(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a Symbol value to a string")),
            ValueKind::BigInt(b) => self.string(&format!("{}", b.0)),
            ValueKind::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                return self.to_string(p);
            }
        })
    }

    pub fn symbol_descriptive(&self, s: JsSymbol<'scope>) -> JsString<'scope> {
        self.string(&format!("Symbol({})", s.description.as_deref().unwrap_or("")))
    }

    pub(crate) const TYPE_NAMES: [&'static str; 8] = ["undefined", "boolean", "number", "string", "symbol", "bigint", "function", "object"];

    /// What `Object.prototype.toString` gives for values that do not say otherwise.
    pub const OBJECT_TEXTS: [&'static str; 12] = [
        "[object Array]",
        "[object Arguments]",
        "[object Function]",
        "[object Error]",
        "[object Boolean]",
        "[object Number]",
        "[object String]",
        "[object RegExp]",
        "[object Date]",
        "[object Object]",
        "[object Undefined]",
        "[object Null]",
    ];

    /// The string of [`Scope::OBJECT_TEXTS`] at `at`.
    pub fn object_text(&self, at: usize) -> crate::JsString<'scope> {
        self.context.type_names.get(Self::TYPE_NAMES.len() + at).copied().unwrap_or_else(|| self.string(Self::OBJECT_TEXTS[at]))
    }

    /// The string of [`Scope::TYPE_NAMES`] with this text, if it is one of them.
    pub(crate) fn type_name(&self, text: &str) -> Option<crate::JsString<'scope>> {
        let at = Self::TYPE_NAMES.iter().position(|n| *n == text)?;
        self.context.type_names.get(at).copied()
    }

    pub fn type_of(&self, v: Value<'scope>) -> &'static str {
        Self::TYPE_NAMES[Self::type_index(v)]
    }

    /// What `typeof` gives, if the string for that is there.
    #[expect(clippy::inline_always, reason = "the interpreter's handler has no call of a function then")]
    #[inline(always)]
    pub fn known_type(&self, v: Value<'scope>) -> Option<Value<'scope>> {
        self.context.type_names.get(Self::type_index(v)).map(|&name| name.into())
    }

    /// The string that `typeof` gives.
    pub(crate) fn type_string(&self, v: Value<'scope>) -> crate::JsString<'scope> {
        let at = Self::type_index(v);
        self.context.type_names.get(at).copied().unwrap_or_else(|| self.string(Self::TYPE_NAMES[at]))
    }

    /// Where the name of the value's type is in [`Scope::TYPE_NAMES`].
    #[inline]
    fn type_index(v: Value<'scope>) -> usize {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => 0,
            ValueKind::Bool(_) => 1,
            ValueKind::Number(_) => 2,
            ValueKind::String(_) => 3,
            ValueKind::Symbol(_) => 4,
            ValueKind::BigInt(_) => 5,
            ValueKind::Object(o) if o.is_callable() => 6,
            ValueKind::Null | ValueKind::Object(_) => 7,
        }
    }

    pub fn to_object(&self, v: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match (v.kind(), self.proto_of(v)) {
            (ValueKind::Object(o), _) | (ValueKind::Undefined, Some(o)) => Ok(o),
            (_, Some(proto)) => Ok(ObjectData { kind: ObjectKind::Primitive(v), proto: Some(proto), ..ObjectData::default() }.alloc(self.mc)),
            (_, None) => Err(self.throw(ErrorKind::Type, "Cannot convert undefined or null to object")),
        }
    }

    pub fn can_be_held_weakly(&self, v: Value<'scope>) -> bool {
        match v.kind() {
            ValueKind::Object(_) => true,
            ValueKind::Symbol(s) => !self.context.symbol_registry.get().get().iter().any(|(_, x)| ScopeLocal::ptr_eq(*x, s)),
            _ => false,
        }
    }

    #[inline]
    pub fn to_integer_or_infinity(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let x = match v.as_number() {
            Some(x) => x,
            None => self.to_number(v)?,
        };
        const I64_SAFE: f64 = 9_223_372_036_854_775_808.0;
        #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "magnitude below 2^63; dropping the fraction is intended")]
        Ok(if x.is_nan() {
            0.0
        } else if x.abs() < I64_SAFE {
            (x as i64) as f64
        } else {
            libm::trunc(x) + 0.0
        })
    }

    pub fn to_length(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let n = self.to_integer_or_infinity(v)?;
        Ok(n.clamp(0.0, MAX_SAFE_INTEGER))
    }
}
