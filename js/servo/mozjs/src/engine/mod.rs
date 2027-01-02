/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! SpiderMonkey's API on our engine (j8).
//!
//! Every `pub(crate) unsafe fn NAME` in this module tree replaces the stub of the SpiderMonkey
//! function `NAME` (see `stub_bindings.py`), so signatures must match the bindgen ones.
//!
//! A `JS::Value` is the engine's own value, and `JSObject*`, `JSString*` and `JS::Symbol*` are the
//! addresses of its heap objects. The collector moves objects, as SpiderMonkey's does, and runs
//! only where Rust asks for it (`JS_GC`, `JS_MaybeGC`); it then traces what Rust keeps rooted (see
//! `gc.rs`). So a raw pointer is good until the next call that may collect, as in SpiderMonkey.

#![allow(non_snake_case)]

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{c_char, c_void, CStr};
use std::ptr;

use j8::executor::Executor;
use j8framework as f;

use crate::sys::jsapi as root;
use crate::sys::jsval::JSVal;

mod across;
mod buffer;
mod builtin;
mod class;
mod clone;
pub(crate) mod debug;
mod error;
mod eval;
mod function;
mod gc;
mod misc;
mod module;
mod object;
mod promise;
mod property;
mod proxy;
mod realm;
mod runtime;
pub mod sampling;
mod stack;
mod scripts;
mod stencil;
pub(crate) mod string;

pub(crate) use across::*;
pub(crate) use buffer::*;
pub(crate) use builtin::*;
pub(crate) use class::*;
pub(crate) use clone::*;
pub use clone::SharedObjects;
pub(crate) use error::*;
pub(crate) use eval::*;
pub(crate) use function::*;
pub(crate) use gc::*;
pub(crate) use misc::*;
pub(crate) use module::*;
pub(crate) use object::*;
pub(crate) use promise::*;
pub(crate) use property::*;
pub(crate) use proxy::*;
pub(crate) use realm::*;
pub(crate) use runtime::*;
pub(crate) use stack::*;
pub(crate) use scripts::*;
pub(crate) use stencil::*;
pub(crate) use string::*;

pub(crate) type Scope = f::Scope<'static, 'static>;
pub(crate) type Value = f::Value<'static>;
pub(crate) type Object = f::JsObject<'static>;
pub(crate) type Str = f::JsString<'static>;
pub(crate) type Symbol = f::JsSymbol<'static>;
pub(crate) type PropertyKey = f::PropertyKey<'static>;

/// What a SpiderMonkey `JSContext*` points to: one per thread.
#[repr(C)]
pub(crate) struct Cx {
    /// First, as the code inlined from SpiderMonkey's headers registers its roots here.
    pub rooting: UnsafeCell<root::JS::RootingContext>,
    /// The scope that is open for as long as the runtime lives.
    scope: Cell<*mut Scope>,
    pub executor: *mut Executor<'static>,
    pub isolate: *mut f::Isolate<'static>,
    platform: *mut HostPlatform,
    /// Entered realms, innermost last. The first is used outside any other, and is never left: it
    /// has no SpiderMonkey global.
    pub realms: RefCell<Vec<std::rc::Rc<RealmData>>>,
    /// Arguments of the native calls being made: the collector updates them in place.
    pub frames: RefCell<Vec<Frame>>,
    /// The properties whose resolve hooks are running, innermost last.
    pub resolving: RefCell<Vec<(*const ClassObject, PropertyKey)>>,
    /// Set while a script is stopped for good, so that nothing catches it.
    pub terminated: Cell<bool>,
    pub roots: Roots,
    pub tasks: Tasks,
    /// Compiled scripts, for the next page.
    pub scripts: std::sync::Arc<Scripts>,
    pub reports: Reports,
    pub options: Options,
    pub modules: Modules,
    /// Interrupts the running script from any thread.
    pub handle: f::IsolateHandle,
    /// Set while the collector runs.
    pub collecting: Cell<bool>,
    pub collect_after_script: Cell<bool>,
    pub warning_reporter: Cell<root::JS::WarningReporter>,
    pub destroy_principals: Cell<root::JSDestroyPrincipalsOp>,
    /// For a runtime with a debugger; null for others.
    hook: *const debug::Hook,
}

/// The arguments of a native call (SpiderMonkey's `vp` array).
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub vp: *mut JSVal,
    pub len: usize,
}

thread_local!(static CURRENT: Cell<*const Cx> = const { Cell::new(ptr::null()) });

impl Cx {
    #[inline]
    pub fn from_raw<'a>(cx: *mut root::JSContext) -> &'a Cx {
        debug_assert!(!cx.is_null());
        unsafe { &*(cx as *const Cx) }
    }

    pub fn as_raw(&self) -> *mut root::JSContext {
        self as *const Cx as *mut root::JSContext
    }

    /// The scope to work in. Calls into the engine reach this again through natives and hooks, so
    /// callers must not hold on to it across them.
    #[allow(clippy::mut_from_ref)]
    #[inline]
    pub fn scope(&self) -> &mut Scope {
        unsafe { &mut *self.scope.get() }
    }

    /// Keeps the collector from running, for hooks called while the engine holds values in Rust.
    pub fn raw(&self) -> j8::executor::RawFrame<'_> {
        unsafe { &*self.executor }.raw_frame(self.scope().stop)
    }

    /// The value of `r`, or `None` with the exception pending (none if the script was stopped).
    pub fn checked<T>(&self, r: Result<T, f::Error>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    /// Leaves the exception for `e` pending.
    pub fn fail(&self, e: f::Error) {
        let a = self.scope();
        match a.raise(e) {
            f::Error::Exception => {}
            f::Error::Terminated => self.terminated.set(true),
            e => {
                let _ = a.throw(f::ErrorKind::Error, &e.to_string());
            }
        }
    }

    /// The error a native that returned false ends with.
    pub fn failure(&self) -> f::Error {
        match self.scope().mc.exception() {
            Some(_) => f::Error::Exception,
            None => f::Error::Terminated,
        }
    }
}

/// The runtime of this thread.
#[inline]
pub(crate) fn current<'a>() -> &'a Cx {
    try_current().expect("no JavaScript runtime on this thread")
}

/// The runtime of this thread, or `None` once it is destroyed.
#[inline]
pub(crate) fn try_current<'a>() -> Option<&'a Cx> {
    unsafe { CURRENT.with(|c| c.get()).as_ref() }
}

#[inline]
pub(crate) fn to_value(v: JSVal) -> Value {
    const { assert!(size_of::<Value>() == size_of::<JSVal>()) };
    let v = unsafe { std::mem::transmute::<u64, Value>(v.asBits_) };
    match v.as_object() {
        Some(o) if unsafe { class::is_shell(from_object(o)) } => to_object(from_object(o)).into(),
        _ => v,
    }
}

#[inline]
pub(crate) fn from_value(v: Value) -> JSVal {
    JSVal { asBits_: unsafe { std::mem::transmute::<Value, u64>(v) } }
}

#[inline]
pub(crate) fn to_values(v: &[JSVal]) -> std::borrow::Cow<'_, [Value]> {
    let is_ready = |v: &JSVal| !v.is_object() || !unsafe { class::is_shell(v.to_object()) };
    if v.iter().all(is_ready) {
        unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<Value>(), v.len()) }.into()
    } else {
        v.iter().map(|v| to_value(*v)).collect()
    }
}

/// The object at a non-null `JSObject*`, made now if there is only its shell.
#[inline]
pub(crate) fn to_object(o: *mut root::JSObject) -> Object {
    debug_assert!(!o.is_null());
    unsafe { f::gc_from_raw(class::out_of_shell(o).cast()) }
}

#[inline]
pub(crate) fn from_object(o: Object) -> *mut root::JSObject {
    o.as_ptr().cast_mut().cast()
}

#[inline]
pub(crate) fn to_object_or_none(o: *mut root::JSObject) -> Option<Object> {
    (!o.is_null()).then(|| to_object(o))
}

#[inline]
pub(crate) fn from_object_or_none(o: Option<Object>) -> *mut root::JSObject {
    o.map_or(ptr::null_mut(), from_object)
}

#[inline]
pub(crate) fn to_str(s: *mut root::JSString) -> Str {
    debug_assert!(!s.is_null());
    unsafe { f::gc_from_raw(s.cast()) }
}

#[inline]
pub(crate) fn from_str(s: Str) -> *mut root::JSString {
    s.as_ptr().cast_mut().cast()
}

#[inline]
pub(crate) fn to_symbol(s: *mut root::JS::Symbol) -> Symbol {
    debug_assert!(!s.is_null());
    unsafe { f::gc_from_raw(s.cast()) }
}

#[inline]
pub(crate) fn from_symbol(s: Symbol) -> *mut root::JS::Symbol {
    s.as_ptr().cast_mut().cast()
}

/// The text of a C string, which SpiderMonkey takes as Latin-1 or as UTF-8 depending on the
/// function; the callers pass ASCII.
pub(crate) unsafe fn text<'a>(s: *const c_char) -> std::borrow::Cow<'a, str> {
    if s.is_null() {
        return "".into();
    }
    let s = CStr::from_ptr(s);
    s.to_str().map_or_else(|_| s.to_string_lossy(), Into::into)
}

pub(crate) type Data = *mut c_void;
