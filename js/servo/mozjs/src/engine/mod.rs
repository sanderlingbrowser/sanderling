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
mod stack;
mod scripts;
mod stencil;
mod string;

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
    pub realms: RealmStack,
    /// Arguments of the native calls being made: the collector updates them in place.
    pub frames: FrameStack,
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
}

/// Sanderling: stack of entered realms paired with cached `entered_depth` and `current_entered`
/// cells so `Cx::is_entered()` and `Cx::entered()` avoid `RefCell::borrow()` on every WebIDL call.
pub(crate) struct RealmStack {
    stack: RefCell<Vec<std::rc::Rc<RealmData>>>,
    /// Number of embedder realms currently entered via `Cx::enter` (0 when only the initial
    /// non-entered base realm is present).
    pub entered_depth: Cell<u32>,
    /// Raw pointer to the innermost entered realm, or null when `entered_depth == 0`.
    pub current_entered: Cell<*mut root::JS::Realm>,
}

impl Default for RealmStack {
    fn default() -> Self {
        Self {
            stack: RefCell::new(Vec::with_capacity(8)),
            entered_depth: Cell::new(0),
            current_entered: Cell::new(ptr::null_mut()),
        }
    }
}

impl RealmStack {
    #[inline]
    pub fn borrow(&self) -> std::cell::Ref<'_, Vec<std::rc::Rc<RealmData>>> {
        self.stack.borrow()
    }

    #[inline]
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<std::rc::Rc<RealmData>>> {
        self.stack.borrow_mut()
    }

    #[inline]
    pub fn reset_entered(&self) {
        self.entered_depth.set(0);
        self.current_entered.set(ptr::null_mut());
    }
}

/// Sanderling: single-threaded native call frame stack backed by `UnsafeCell` to eliminate
/// two `RefCell::borrow_mut()` calls on every WebIDL/native invocation.
pub(crate) struct FrameStack(UnsafeCell<Vec<Frame>>);

impl Default for FrameStack {
    fn default() -> Self {
        Self(UnsafeCell::new(Vec::with_capacity(16)))
    }
}

#[cold]
#[inline(never)]
fn push_frame_slow(frames: &mut Vec<Frame>, frame: Frame) {
    frames.push(frame);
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

    /// Sanderling: pushes a native call frame without `RefCell` borrow-flag overhead.
    ///
    /// # Safety
    /// Must not be called concurrently with another borrow of `self.frames` (such as GC tracing).
    #[inline]
    pub(crate) unsafe fn push_frame(&self, frame: Frame) {
        let frames = &mut *self.frames.0.get();
        let len = frames.len();
        if len < frames.capacity() {
            frames.as_mut_ptr().add(len).write(frame);
            frames.set_len(len + 1);
        } else {
            push_frame_slow(frames, frame);
        }
    }

    /// Sanderling: pops the top native call frame without `RefCell` borrow-flag overhead.
    ///
    /// # Safety
    /// `self.frames` must be non-empty and must not be concurrently borrowed.
    #[inline]
    pub(crate) unsafe fn pop_frame(&self) {
        let frames = &mut *self.frames.0.get();
        let len = frames.len();
        debug_assert!(len > 0, "pop_frame on empty frame stack");
        frames.set_len(len - 1);
    }

    /// Sanderling: read-only slice view of active native call frames for stop-the-world GC tracing.
    ///
    /// # Safety
    /// Must not be called while `push_frame` or `pop_frame` is mutating `self.frames`.
    #[inline]
    pub(crate) unsafe fn frames_slice(&self) -> &[Frame] {
        (*self.frames.0.get()).as_slice()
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
    CStr::from_ptr(s).to_string_lossy()
}

pub(crate) type Data = *mut c_void;
