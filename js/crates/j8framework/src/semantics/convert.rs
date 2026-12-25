//! Type conversion (ECMA-262 7.1) and `typeof`.

use super::errors::ErrorKind;
use super::numbers::{MAX_SAFE_INTEGER, modulo_u32, number_text, parse_number};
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
        v.as_object().is_some_and(|o| o.is_callable())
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
        if !exotic.is_nullish() {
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
                let r = self.call(f, v, &[])?;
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
            ValueKind::Undefined | ValueKind::Uninit => self.context.known_shapes.text(self.mc, "undefined"),
            ValueKind::Null => self.context.known_shapes.text(self.mc, "null"),
            ValueKind::Bool(true) => self.context.known_shapes.text(self.mc, "true"),
            ValueKind::Bool(false) => self.context.known_shapes.text(self.mc, "false"),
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

    /// The string of [`Scope::TYPE_NAMES`] with this text, if it is one of them.
    pub(crate) fn type_name(&self, text: &str) -> Option<crate::JsString<'scope>> {
        let at = Self::TYPE_NAMES.iter().position(|n| *n == text)?;
        self.context.type_names.get(at).copied()
    }

    pub fn type_of(&self, v: Value<'scope>) -> &'static str {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => "undefined",
            ValueKind::Bool(_) => "boolean",
            ValueKind::Number(_) => "number",
            ValueKind::String(_) => "string",
            ValueKind::Symbol(_) => "symbol",
            ValueKind::BigInt(_) => "bigint",
            ValueKind::Object(o) if o.is_callable() => "function",
            ValueKind::Null | ValueKind::Object(_) => "object",
        }
    }

    pub fn to_object(&self, v: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match (v.kind(), self.proto_of(v)) {
            (ValueKind::Object(o), _) => Ok(o),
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
