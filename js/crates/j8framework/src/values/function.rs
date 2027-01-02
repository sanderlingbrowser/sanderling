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
    /// The global object of their realm, which lasts as long as one of its functions: others may still call that.
    pub global: crate::GcSlot<'scope, crate::Object<'scope>>,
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
    pub twin: Option<&'static Twin>,
}

/// A native function that calls another one for each element, and can be done by a function of a script instead: machine code calls that and its callback
/// without the engine in between. The executor has them.
#[derive(Clone, Copy)]
pub struct Twin {
    /// Which of them it is.
    pub which: u8,
    /// What it gets for `this` and these arguments, the first of which is a function of a script. None if it cannot do that. Runs no script and does not collect.
    pub ready: for<'scope> fn(&mut Scope<'scope, '_>, Value<'scope>, &[Value<'scope>]) -> Option<[Value<'scope>; Twin::ARGUMENTS]>,
}

impl Twin {
    pub const ARGUMENTS: usize = 4;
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
    /// It is `Array.prototype.push`, which machine code does by itself for the most part, and this gives no answers for.
    Push,
    /// It is `Object.prototype.hasOwnProperty`. Nor for this, nor for those after it.
    HasOwn,
    /// It is `Object.hasOwn`.
    HasOwnOf,
    /// It is `Function.prototype.call` for `Object.prototype.hasOwnProperty`. No function has this one, only calls have.
    HasOwnCalled,
    /// It is `Reflect.get`.
    Get,
}

impl Asks {
    pub const ALL: [Self; 14] = [
        Self::Nothing,
        Self::WeakGet,
        Self::WeakMapHas,
        Self::WeakSetHas,
        Self::MapGet,
        Self::MapHas,
        Self::SetHas,
        Self::SetAdd,
        Self::IsArray,
        Self::Push,
        Self::HasOwn,
        Self::HasOwnOf,
        Self::HasOwnCalled,
        Self::Get,
    ];

    /// How many arguments machine code needs.
    pub fn least(self) -> u16 {
        if matches!(self, Self::HasOwnOf | Self::HasOwnCalled | Self::Get) { 2 } else { 1 }
    }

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
            Self::Nothing | Self::IsArray | Self::Push | Self::HasOwn | Self::HasOwnOf | Self::HasOwnCalled | Self::Get => None,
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
    /// `byteLength` of typed arrays, and then their `byteOffset`.
    TypedArrayBytes,
    TypedArrayOffset,
    /// `byteLength` of a `DataView`, and then its `byteOffset`.
    ViewBytes,
    ViewOffset,
    /// `byteLength` of an `ArrayBuffer` that is not shared.
    BufferBytes,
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
    Clz32,
    // Those from here on are worked out by the functions of [`Self::WORKS`].
    Cbrt,
    Exp,
    Expm1,
    Log,
    Log2,
    Log10,
    Log1p,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Hypot,
}

impl Reads {
    /// The function `name` of `Math`, if it is one of these.
    pub fn of_math(name: &str) -> Option<Self> {
        Some(match name {
            "abs" => Self::Abs,
            "floor" => Self::Floor,
            "ceil" => Self::Ceil,
            "trunc" => Self::Trunc,
            "round" => Self::Round,
            "sqrt" => Self::Sqrt,
            "fround" => Self::Fround,
            "min" => Self::Min,
            "max" => Self::Max,
            "imul" => Self::Imul,
            "clz32" => Self::Clz32,
            "cbrt" => Self::Cbrt,
            "exp" => Self::Exp,
            "expm1" => Self::Expm1,
            "log" => Self::Log,
            "log2" => Self::Log2,
            "log10" => Self::Log10,
            "log1p" => Self::Log1p,
            "sin" => Self::Sin,
            "cos" => Self::Cos,
            "tan" => Self::Tan,
            "asin" => Self::Asin,
            "acos" => Self::Acos,
            "atan" => Self::Atan,
            "atan2" => Self::Atan2,
            "pow" => Self::Pow,
            "hypot" => Self::Hypot,
            _ => return None,
        })
    }

    /// Whether it is a function of `Math` that machine code does by itself if it gets `count` arguments, all numbers.
    pub fn takes(self, count: u16) -> bool {
        match self {
            Self::Abs | Self::Floor | Self::Ceil | Self::Trunc | Self::Round | Self::Sqrt | Self::Fround | Self::Clz32 => count == 1,
            Self::Min | Self::Max => (2..=Self::MOST).contains(&count),
            Self::Imul | Self::Atan2 | Self::Pow => count == 2,
            Self::Hypot => count == 2 || count == 3,
            Self::Nothing
            | Self::Given
            | Self::Constant
            | Self::TypedArrayLength
            | Self::MapSize
            | Self::SetSize
            | Self::TypedArrayBytes
            | Self::TypedArrayOffset
            | Self::ViewBytes
            | Self::ViewOffset
            | Self::BufferBytes
            | Self::CharCodeAt => false,
            _ => self.work().is_some() && count == 1,
        }
    }

    /// What works out each of the functions of `Math` that take more than a few instructions, of numbers. Those that are not given are NaN.
    pub const WORKS: [fn(f64, f64, f64) -> f64; 16] = [
        |x, _, _| libm::cbrt(x),
        |x, _, _| crate::exp(x),
        |x, _, _| libm::expm1(x),
        |x, _, _| libm::log(x),
        |x, _, _| libm::log2(x),
        |x, _, _| libm::log10(x),
        |x, _, _| libm::log1p(x),
        |x, _, _| libm::sin(x),
        |x, _, _| libm::cos(x),
        |x, _, _| libm::tan(x),
        |x, _, _| libm::asin(x),
        |x, _, _| libm::acos(x),
        |x, _, _| libm::atan(x),
        |y, x, _| libm::atan2(y, x),
        |x, y, _| crate::semantics::numbers::pow(x, y),
        |x, y, z| if z.is_nan() { Self::hypot([x, y].map(libm::fabs)) } else { Self::hypot([x, y, z].map(libm::fabs)) },
    ];

    /// Which of [`Self::WORKS`] it is.
    pub fn work(self) -> Option<usize> {
        (self as usize).checked_sub(Self::Cbrt as usize)
    }

    /// `Math.hypot` of the lengths of these sides.
    pub fn hypot(sides: impl IntoIterator<Item = f64, IntoIter: Clone>) -> f64 {
        let sides = sides.into_iter();
        if sides.clone().any(|x| x == f64::INFINITY) {
            return f64::INFINITY;
        }
        if sides.clone().any(f64::is_nan) {
            return f64::NAN;
        }
        let longest = sides.clone().fold(0.0, f64::max);
        if longest == 0.0 {
            return 0.0;
        }
        // Measured against the longest side, so that no square overflows, and summed with what each addition rounds away.
        let (mut sum, mut lost) = (0.0, 0.0);
        for x in sides {
            let part = x / longest;
            let next = part * part - lost;
            let total = sum + next;
            lost = (total - sum) - next;
            sum = total;
        }
        libm::sqrt(sum) * longest
    }

    /// So many numbers at most are compared without a call.
    const MOST: u16 = 6;

    /// What the getter gives for `o`, unless that is to throw.
    pub fn of(self, o: JsObject<'_>) -> Option<f64> {
        let n = match (self, &o.borrow().kind) {
            (Self::TypedArrayLength, ObjectKind::TypedArray(kind, view)) => Scope::view_length(view, kind.size()).unwrap_or(0),
            (Self::MapSize, ObjectKind::Map(c)) | (Self::SetSize, ObjectKind::Set(c)) if !c.weak => c.size,
            (Self::TypedArrayBytes, ObjectKind::TypedArray(kind, view)) => Scope::view_length(view, kind.size()).unwrap_or(0) * kind.size(),
            (Self::TypedArrayOffset, ObjectKind::TypedArray(kind, view)) => Scope::view_length(view, kind.size()).map_or(0, |_| view.offset),
            (Self::ViewBytes, ObjectKind::DataView(view)) => Scope::view_length(view, 1)?,
            (Self::ViewOffset, ObjectKind::DataView(view)) => Scope::view_length(view, 1).map(|_| view.offset)?,
            (Self::BufferBytes, ObjectKind::ArrayBuffer(data)) if !data.shared => data.bytes().map_or(0, crate::Backing::len),
            _ => return None,
        };
        #[expect(clippy::cast_precision_loss, reason = "no length is that large")]
        Some(n as f64)
    }
}

/// Whether a function only calls another, which then needs no call of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Forward {
    #[default]
    No,
    Call,
    Apply,
    /// `Reflect.apply`, whose receiver has nothing to do with the call.
    Reflect,
}

impl Native {
    /// The names of the functions with a [`Self::quick`] that calls are likely to be of, for those that have not run yet.
    pub const QUICK: [&'static str; 87] = [
        "Number", "Object", "String", "acos", "add", "asin", "at", "atan", "atan2", "cbrt", "charAt", "codePointAt", "cos", "delete", "endsWith",
        "exec", "exp", "expm1", "fromCharCode", "get", "getDate", "getDay", "getFloat32", "getFloat64", "getFullYear", "getHours", "getInt16",
        "getInt32", "getInt8", "getMilliseconds", "getMinutes", "getMonth", "getPrototypeOf", "getSeconds", "getTime", "getUint16", "getUint32",
        "getUint8", "has", "hasOwn", "hasOwnProperty", "hypot", "includes", "indexOf", "is", "isArray", "isExtensible", "isFinite", "isFrozen",
        "isInteger", "isNaN", "isSealed", "join", "lastIndexOf", "localeCompare", "log", "log10", "log1p", "log2", "parseFloat", "parseInt", "pop",
        "pow", "push", "random", "set", "setFloat32", "setFloat64", "setInt16", "setInt32", "setInt8", "setUint16", "setUint32", "setUint8", "sign",
        "sin", "slice", "split", "startsWith", "substring", "tan", "test", "toFixed", "toLowerCase", "toString", "toUpperCase", "trim",
    ];

    pub fn function(f: NativeFn) -> Self {
        Self { f, constructor: false, forward: Forward::No, reads: Reads::Nothing, quick: None, asks: Asks::Nothing, twin: None }
    }

    pub fn constructor(f: NativeFn) -> Self {
        Self { f, constructor: true, forward: Forward::No, reads: Reads::Nothing, quick: None, asks: Asks::Nothing, twin: None }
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

/// What a getter, the first object, gives for the second, without a call. None if it takes one after all.
pub type QuietFn = for<'scope> fn(JsObject<'scope>, JsObject<'scope>) -> Option<Value<'scope>>;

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
    /// For a getter that only reads: it runs no script, throws nothing and never has the heap collected, so that it needs nothing of a call.
    #[collect(require_static)]
    pub quiet: Option<QuietFn>,
}

impl fmt::Debug for NativeClosure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeClosure").field("slots", &self.slots.len()).finish()
    }
}
