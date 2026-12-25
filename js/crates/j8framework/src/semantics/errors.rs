//! Errors: making them, throwing them, and what they say.

use super::numbers::number_text;
use crate::ValueKind;
use crate::{Error, JsObject, Key, ObjectData, ObjectKind, Property, Scope, Value};
use alloc::format;
use alloc::string::String;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    Error,
    Type,
    Reference,
    Range,
    Syntax,
    Eval,
    Uri,
    Aggregate,
    Suppressed,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 9] = [ErrorKind::Error, ErrorKind::Type, ErrorKind::Reference, ErrorKind::Range, ErrorKind::Syntax, ErrorKind::Eval, ErrorKind::Uri, ErrorKind::Aggregate, ErrorKind::Suppressed];

    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Error => "Error",
            ErrorKind::Type => "TypeError",
            ErrorKind::Reference => "ReferenceError",
            ErrorKind::Range => "RangeError",
            ErrorKind::Syntax => "SyntaxError",
            ErrorKind::Eval => "EvalError",
            ErrorKind::Uri => "URIError",
            ErrorKind::Aggregate => "AggregateError",
            ErrorKind::Suppressed => "SuppressedError",
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn error(&self, kind: ErrorKind, message: &str) -> JsObject<'scope> {
        let e = ObjectData { kind: ObjectKind::Error(self.capture()), proto: Some(self.context.error_proto(kind)), ..ObjectData::default() }.alloc(self.mc);
        let m = self.string(message);
        e.define(self.mc, "message", Property::hidden(m.into()));
        e
    }

    pub fn throw(&self, kind: ErrorKind, message: &str) -> Error {
        self.throw_value(self.error(kind, message).into())
    }

    pub fn module_not_found(&self, referrer: &str, specifier: &str) -> Error {
        let message = if referrer.is_empty() { alloc::format!("Cannot find module '{specifier}'") } else { alloc::format!("Cannot find module '{specifier}' imported from '{referrer}'") };
        self.throw(ErrorKind::Type, &message)
    }

    pub fn throw_value(&self, v: Value<'scope>) -> Error {
        self.mc.raise(v)
    }

    pub fn rethrow(&self, v: Value<'scope>) -> Error {
        self.mc.rethrow(v)
    }

    pub fn take_exception(&self) -> Value<'scope> {
        self.mc.take_exception().unwrap_or_default()
    }

    pub(super) fn nullish_error(&self, target: Value<'scope>, verb: &str, key: &str) -> Error {
        let what = if target == Value::Undefined { "undefined" } else { "null" };
        let doing = if verb == "set" { "setting" } else { "reading" };
        self.throw(ErrorKind::Type, &format!("Cannot {verb} properties of {what} ({doing} '{key}')"))
    }

    pub(super) fn set_failure(&self, target: Value<'scope>, key: &str) -> Error {
        if let Some(o) = target.as_object() {
            let d = o.borrow();
            if d.object().non_extensible() && d.own_slot(self.mc, Key::Str(key)).is_none() {
                return self.throw(ErrorKind::Type, &format!("Cannot add property {key}, object is not extensible"));
            }
        }
        self.read_only(key)
    }

    pub(super) fn read_only(&self, key: &str) -> Error {
        self.throw(ErrorKind::Type, &format!("Cannot assign to read only property '{key}'"))
    }

    pub fn describe(&self, v: Value<'scope>) -> String {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => String::from("undefined"),
            ValueKind::Null => String::from("null"),
            ValueKind::Bool(b) => String::from(if b { "true" } else { "false" }),
            ValueKind::Number(x) => String::from(&*number_text(x)),
            ValueKind::String(s) => format!("\"{}\"", &**s),
            ValueKind::Symbol(s) => String::from(&**self.symbol_descriptive(s)),
            ValueKind::BigInt(b) => format!("{}n", b.0),
            ValueKind::Object(o) => {
                let d = o.borrow();
                if d.kind.is_callable() {
                    match d.object().get_own(self.mc, "name").and_then(|p| p.value()).map(Value::kind) {
                        Some(ValueKind::String(n)) if !n.is_empty() => String::from(&**n),
                        _ => String::from("function"),
                    }
                } else if matches!(d.kind, ObjectKind::Array) {
                    String::from("[object Array]")
                } else {
                    String::from("#<Object>")
                }
            }
        }
    }
}
