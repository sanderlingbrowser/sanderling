//! Functions: closures, natives, bound functions and the code they run.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Collect;
use crate::{Error, FuncId, ObjectKind, Scope, SmallStr, Value};
use core::cell::Cell;
use alloc::vec::Vec;
use core::fmt;

pub type NativeFn = for<'scope, 'x> fn(&mut Scope<'scope, 'x>, Value<'scope>, &[Value<'scope>]) -> Result<Value<'scope>, Error>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Closure<'scope> {
    pub func: FuncId,
    pub env: Option<JsEnv<'scope>>,
    pub code: Option<Code>,
}

impl<'scope> Closure<'scope> {
    pub fn new(func: FuncId, env: Option<JsEnv<'scope>>) -> Self {
        Self { func, env, code: None }
    }
}

#[derive(Debug)]
pub struct FunctionInfo {
    pub name: SmallStr,
    pub length: u16,
    /// Where the [`ScriptInfo`] is, 0 until that is known.
    script: Cell<usize>,
}

impl FunctionInfo {
    pub fn new(name: &str, length: u16) -> Self {
        Self { name: name.into(), length, script: Cell::new(0) }
    }

    pub fn script(&self) -> Option<Code> {
        let id = self.script.get();
        core::num::NonZeroUsize::new(id).map(Code)
    }

    pub fn set_script(&self, info: Code) {
        self.script.set(info.id());
    }
}

/// What the functions of a script share.
pub struct ScriptInfo<'scope> {
    /// `Object.prototype` where the script's functions are made: what their own `prototype` objects inherit from.
    pub object_proto: crate::GcSlot<'scope, crate::Object<'scope>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code(core::num::NonZeroUsize);

impl Code {
    pub fn new(handle: crate::Handle<'_, impl crate::Trace>) -> Self {
        Self(core::num::NonZeroUsize::new(handle.id()).expect("an address"))
    }

    pub fn id(self) -> usize {
        self.0.get()
    }

    pub unsafe fn from_id(id: usize) -> Self {
        Self(core::num::NonZeroUsize::new(id).expect("an address"))
    }

    fn erased<'scope>(self) -> crate::Handle<'scope, crate::Erased> {
        unsafe { paragc::Handle::from_id(self.0.get()) }
    }

    #[inline]
    pub unsafe fn info<'e>(self) -> &'e FunctionInfo {
        unsafe { self.get() }
    }

    #[inline]
    pub unsafe fn get<'e, T>(self) -> &'e T {
        unsafe { &*self.erased().get().as_ptr().cast::<T>() }
    }
}

unsafe impl crate::Trace for Code {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.erased().trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.trace(t);
    }
}

#[derive(Clone, Copy, Collect)]
#[collect(require_static)]
#[repr(C)]
pub struct Native {
    pub f: NativeFn,
    pub constructor: bool,
    pub forward: Forward,
    pub reads: Reads,
    pub quick: Option<QuickFn>,
    pub asks: Asks,
}

/// What a method of a map or set only looks up, for machine code to ask for with nothing but the map and the key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Asks {
    /// It is another function.
    #[default]
    Nothing,
    WeakGet,
    WeakMapHas,
    WeakSetHas,
    MapGet,
    MapHas,
    SetHas,
    /// Gives the set if the key is in it.
    SetAdd,
    /// Whether the key is an array: that is `Array.isArray`, and the map says nothing.
    IsArray,
}

impl Asks {
    pub const ALL: [Self; 9] = [Self::Nothing, Self::WeakGet, Self::WeakMapHas, Self::WeakSetHas, Self::MapGet, Self::MapHas, Self::SetHas, Self::SetAdd, Self::IsArray];

    /// The answer, unless `this` is something else or has to change first.
    #[inline]
    pub fn answer<'scope>(self, this: Value<'scope>, key: Value<'scope>) -> Option<Value<'scope>> {
        use crate::ObjectKind;
        if self == Self::IsArray {
            return match key.as_object() {
                None => Some(false.into()),
                // Others may stand for one.
                Some(o) if o.get().is_array() || o.get().is_plain() => Some(o.get().is_array().into()),
                Some(_) => None,
            };
        }
        let o = this.as_object()?;
        // SAFETY: nothing here runs a script, collects or changes an object.
        let (map, c) = match unsafe { o.get().peek_kind() }? {
            ObjectKind::Map(c) => (true, c),
            ObjectKind::Set(c) => (false, c),
            _ => return None,
        };
        let of_map = matches!(self, Self::WeakGet | Self::WeakMapHas | Self::MapGet | Self::MapHas);
        if map != of_map {
            return None;
        }
        match self {
            Self::Nothing | Self::IsArray => None,
            Self::WeakGet => c.weak_entries()?.peek(key).map(Option::unwrap_or_default),
            Self::WeakMapHas | Self::WeakSetHas => c.weak_entries()?.peek(key).map(|found| found.is_some().into()),
            _ if c.weak => None,
            Self::MapGet => Some(c.get(key).unwrap_or_default()),
            Self::MapHas | Self::SetHas => Some(c.has(key).into()),
            Self::SetAdd => c.has(key).then_some(this),
        }
    }
}

/// What a native does in its common cases, in which it runs no script, throws nothing and stops nowhere: it needs nothing of a call then. None, and
/// nothing done that shows, if the native itself has to be called.
pub type QuickFn = for<'scope, 'x> fn(&mut Scope<'scope, 'x>, Value<'scope>, &[Value<'scope>]) -> Option<Value<'scope>>;

/// What a function does that only reads or works out a number: it needs no call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Reads {
    /// It is another function.
    #[default]
    Nothing,
    /// A function of a script that only gives a variable or a property.
    Given,
    /// A getter that always gives the same for an object.
    Constant,
    TypedArrayLength,
    MapSize,
    SetSize,
    /// `String.prototype.charCodeAt`, which is no getter. Nor are the functions of `Math` after it.
    CharCodeAt,
    Abs,
    Floor,
    Ceil,
    Trunc,
    Round,
    Sqrt,
    Fround,
    Min,
    Max,
    Imul,
}

impl Reads {
    /// The function `name` of `Math`, if it is one of these, and how many arguments it takes.
    pub fn of_math(name: &str) -> Option<(Self, u16)> {
        Some(match name {
            "abs" => (Self::Abs, 1),
            "floor" => (Self::Floor, 1),
            "ceil" => (Self::Ceil, 1),
            "trunc" => (Self::Trunc, 1),
            "round" => (Self::Round, 1),
            "sqrt" => (Self::Sqrt, 1),
            "fround" => (Self::Fround, 1),
            "min" => (Self::Min, 2),
            "max" => (Self::Max, 2),
            "imul" => (Self::Imul, 2),
            _ => return None,
        })
    }

    /// What the getter gives for `o`, unless that is to throw.
    pub fn of(self, o: JsObject<'_>) -> Option<f64> {
        let n = match (self, &o.borrow().kind) {
            (Self::TypedArrayLength, ObjectKind::TypedArray(kind, view)) => Scope::view_length(view, kind.size()).unwrap_or(0),
            (Self::MapSize, ObjectKind::Map(c)) | (Self::SetSize, ObjectKind::Set(c)) if !c.weak => c.size,
            _ => return None,
        };
        #[expect(clippy::cast_precision_loss, reason = "no length is that large")]
        Some(n as f64)
    }
}

/// Whether a function only calls another, which then needs no call of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Forward {
    #[default]
    No,
    Call,
    Apply,
    /// `Reflect.apply`, whose receiver has nothing to do with the call.
    Reflect,
}

impl Native {
    /// The names of the functions that have a [`Self::quick`].
    pub const QUICK: [&'static str; 39] = [
        "acos", "add", "asin", "at", "atan", "atan2", "cbrt", "charAt", "codePointAt", "cos", "delete", "endsWith", "exp", "expm1", "fromCharCode", "get", "has", "hasOwnProperty", "hypot", "includes",
        "indexOf", "isArray", "lastIndexOf", "log", "log10", "log1p", "log2", "pop", "pow", "push", "set", "sign", "sin", "slice", "startsWith", "substring", "tan", "test", "toLowerCase",
    ];

    pub fn function(f: NativeFn) -> Self {
        Self { f, constructor: false, forward: Forward::No, reads: Reads::Nothing, quick: None, asks: Asks::Nothing }
    }

    pub fn constructor(f: NativeFn) -> Self {
        Self { f, constructor: true, forward: Forward::No, reads: Reads::Nothing, quick: None, asks: Asks::Nothing }
    }
}

impl fmt::Debug for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Native")
    }
}

const _: () = assert!(core::mem::offset_of!(Native, f) == 0);

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct Bound<'scope> {
    pub target: Value<'scope>,
    pub this: Value<'scope>,
    pub args: Vec<Value<'scope>>,
}

pub type ClosureFn = for<'scope, 'x> fn(&mut Scope<'scope, 'x>, JsObject<'scope>, Value<'scope>, &[Value<'scope>]) -> Result<Value<'scope>, Error>;

#[derive(Collect)]
#[collect(no_drop)]
pub struct NativeClosure<'scope> {
    #[collect(require_static)]
    pub f: ClosureFn,
    pub slots: Vec<Value<'scope>>,
    #[collect(require_static)]
    pub constructor: bool,
    /// It is a getter that always gives the same for an object, so that it need not be called again and again.
    #[collect(require_static)]
    pub constant: bool,
}

impl fmt::Debug for NativeClosure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeClosure").field("slots", &self.slots.len()).finish()
    }
}
