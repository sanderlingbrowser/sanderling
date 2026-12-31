/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Collection: Rust's roots, and SpiderMonkey's tracing API on the engine's collector.
//!
//! What Rust roots hangs from one heap object, `HostRoots`, whose `Trace` walks the lists of
//! `Rooted` values and calls the embedder's tracers. The write barriers of `Heap<T>` do nothing,
//! because every collection is a full one (`Executor::unseen_writes`).

use super::*;
use crate::sys::jsgc::{CustomAutoRooterVFTable, RootKind, Rooted, RootedBase, RootedVFTable};

#[derive(Default)]
pub(crate) struct Roots {
    tracers: RefCell<Vec<(root::JSTraceDataOp, Data)>>,
    /// Places registered by `AddRawValueRoot`. The objects there do not move: Servo keeps the address
    /// of one next to its root, where only a write barrier of the embedder's heap would find it.
    places: RefCell<Vec<*mut JSVal>>,
    /// Strings that live as long as the runtime.
    pub pinned: RefCell<Vec<*mut root::JSString>>,
    pub names: Names,
    /// Lists made by `CreateRootedIdVector`.
    pub ids: RefCell<Vec<*mut Vec<root::jsid>>>,
    /// Lists made by `CreateRootedObjectVector`.
    pub objects: RefCell<Vec<*mut Vec<*mut root::JSObject>>>,
    object: RefCell<Option<f::ScopeGlobal<'static, HostRootsBrand>>>,
}

pub(crate) struct HostRoots(*const Cx);

paragc::brand!(pub(crate) HostRootsBrand = for<'heap, 'scope> HostRoots);

unsafe impl Send for HostRoots {}
unsafe impl Sync for HostRoots {}

/// What a SpiderMonkey `JSTracer*` points to.
pub(crate) struct Tracer {
    tracer: *mut (),
    /// The collection moves objects: the places traced are to be rewritten.
    moves: bool,
}

impl Tracer {
    pub fn with(t: &mut f::Tracer<'_>, moves: bool, f: impl FnOnce(*mut root::JSTracer)) {
        let mut tracer = Tracer { tracer: ptr::from_mut(t).cast(), moves };
        f(ptr::from_mut(&mut tracer).cast());
    }

    pub unsafe fn trace<T: f::Trace>(trc: *mut root::JSTracer, place: *mut T) {
        let trc = &*(trc as *const Tracer);
        let t = &mut *trc.tracer.cast::<f::Tracer<'_>>();
        if trc.moves {
            (*place).relocate(t);
        } else {
            (*place).trace(t);
        }
    }

    pub unsafe fn value(trc: *mut root::JSTracer, place: *mut JSVal) {
        Self::trace::<Value>(trc, place.cast());
    }

    /// Traces a pointer to a heap object of type `T`, if not null.
    unsafe fn pointer<T: f::Trace + 'static, P>(trc: *mut root::JSTracer, place: *mut *mut P) {
        if !(*place).is_null() {
            Self::trace::<f::ScopeLocal<'static, T>>(trc, place.cast());
        }
    }

    pub unsafe fn object(trc: *mut root::JSTracer, place: *mut *mut root::JSObject) {
        Self::pointer::<f::Object<'static>, _>(trc, place);
    }

    unsafe fn string(trc: *mut root::JSTracer, place: *mut *mut root::JSString) {
        Self::pointer::<f::JsStr<'static>, _>(trc, place);
    }

    unsafe fn symbol(trc: *mut root::JSTracer, place: *mut *mut root::JS::Symbol) {
        Self::pointer::<f::SymbolData, _>(trc, place);
    }

    unsafe fn id(trc: *mut root::JSTracer, place: *mut root::jsid) {
        let id = *place;
        if id.is_symbol() {
            let mut s = id.to_symbol();
            Self::symbol(trc, &mut s);
            *place = crate::sys::jsid::SymbolId(s);
        } else if id.is_string() && id.asBits_ != 0 {
            let mut s = id.to_string();
            Self::string(trc, &mut s);
            *place = crate::sys::jsid::StringId(s);
        }
    }

    unsafe fn bigint(trc: *mut root::JSTracer, place: *mut *mut root::JS::BigInt) {
        if (*place).is_null() {
            return;
        }
        let mut v = crate::sys::jsval::BigIntValue(&**place);
        Self::value(trc, &mut v);
        *place = v.to_bigint();
    }
}

impl HostRoots {
    unsafe fn each(&self, trc: *mut root::JSTracer) {
        let cx = &*self.0;
        cx.roots.names.clear();
        let rooting = cx.rooting.get();
        for (kind, head) in (&(*rooting).stackRoots_.0).iter().enumerate() {
            let mut at = (*head) as *mut RootedBase;
            while let Some(base) = at.as_mut() {
                Self::rooted(trc, kind, base);
                at = base.prev;
            }
        }
        for head in &(*rooting).autoGCRooters_.0 {
            let mut at = (*head) as *mut root::JS::AutoGCRooter;
            while !at.is_null() {
                Self::auto_rooter(trc, at);
                at = (*at).down;
            }
        }
        for (op, data) in cx.roots.tracers.borrow().iter() {
            if let Some(op) = op {
                op(trc, *data);
            }
        }
        for place in cx.roots.places.borrow().iter() {
            Tracer::value(trc, *place);
        }
        for string in cx.roots.pinned.borrow_mut().iter_mut() {
            Tracer::string(trc, string);
        }
        for ids in cx.roots.ids.borrow().iter() {
            for id in (**ids).iter_mut() {
                Tracer::id(trc, id);
            }
        }
        for objects in cx.roots.objects.borrow().iter() {
            for object in (**objects).iter_mut() {
                Tracer::object(trc, object);
            }
        }
        cx.tasks.trace(trc);
        for realm in cx.realms.borrow().iter() {
            realm.trace(trc);
        }
        // Sanderling: read-only slice view of `FrameStack` (`UnsafeCell<Vec<Frame>>`) during GC.
        for frame in cx.frames_slice() {
            for i in 0..frame.len {
                Tracer::value(trc, frame.vp.add(i));
            }
        }
    }

    /// The rooters that Rust makes are all of the `Custom` kind: a C++ object, whose vtable is
    /// the word before the rooter.
    unsafe fn auto_rooter(trc: *mut root::JSTracer, at: *mut root::JS::AutoGCRooter) {
        let this = at.cast::<*const CustomAutoRooterVFTable>().sub(1);
        ((**this).trace)(this.cast(), trc);
    }

    unsafe fn rooted(trc: *mut root::JSTracer, kind: usize, base: &mut RootedBase) {
        use root::JS::RootKind as K;
        /// The value rooted by `base`, which has no vtable before it.
        unsafe fn data<T: RootKind<Vtable = ()>>(base: *mut RootedBase) -> *mut T {
            &raw mut (*base.cast::<Rooted<T>>()).data
        }
        let base = ptr::from_mut(base);
        match kind {
            k if k == K::Object as usize => Tracer::object(trc, data(base)),
            k if k == K::String as usize => Tracer::string(trc, data(base)),
            k if k == K::Symbol as usize => Tracer::symbol(trc, data(base)),
            k if k == K::Id as usize => Tracer::id(trc, data(base)),
            k if k == K::Value as usize => Tracer::value(trc, data(base)),
            k if k == K::BigInt as usize => Tracer::bigint(trc, data(base)),
            k if k == K::Script as usize => Script::trace(trc, *data::<*mut root::JSScript>(base)),
            k if k == K::Traceable as usize => {
                let this = base.cast::<*const RootedVFTable>().sub(1);
                ((**this).trace)(this.cast(), trc, c"rooted".as_ptr());
            }
            kind => unreachable!("root kind {kind}"),
        }
    }
}

unsafe impl f::Trace for HostRoots {
    fn trace(&self, t: &mut f::Tracer<'_>) {
        if !t.leave_to_caller() {
            Tracer::with(t, false, |trc| unsafe { self.each(trc) });
        }
    }

    fn relocate(&mut self, t: &mut f::Tracer<'_>) {
        if !t.leave_to_caller() {
            Tracer::with(t, true, |trc| unsafe { self.each(trc) });
        }
    }
}

impl Cx {
    pub fn install_roots(&self) {
        let mc = self.scope().mc;
        let this: *const Self = self;
        // Until `drop_roots`, `this` is there and what its places hold is alive.
        unsafe {
            mc.keep_in_place(move |keep| {
                for place in (*this).roots.places.borrow().iter() {
                    if (**place).is_object() {
                        // It may be a shell, and is to stay one.
                        keep((**place).to_object().cast_const().cast());
                    }
                }
            });
        }
        let object = mc.alloc(HostRoots(self));
        *self.roots.object.borrow_mut() = Some(mc.stash::<HostRootsBrand>(object));
    }

    pub fn drop_roots(&self) {
        self.roots.object.borrow_mut().take();
        self.roots.tracers.borrow_mut().clear();
        self.roots.places.borrow_mut().clear();
        self.roots.names.clear();
        // Sanderling: keep cached realm state consistent right before `JS_DestroyContext` clears `realms`.
        self.realms.reset_entered();
    }

    /// Collects now, unless code of the engine's own is on the stack.
    pub fn collect(&self) -> bool {
        let a = self.scope();
        self.collecting.set(true);
        self.scripts.forget();
        j8::compiler::forget_late_trees();
        for realm in all_realms() {
            // A realm is known for as long as it is there.
            unsafe { &*realm }.context().get().forget_regexps(a.mc);
        }
        let done = unsafe { &*self.executor }.collect_for_host(a);
        self.collecting.set(false);
        done
    }

    /// Whether scripts have made half of what makes a collection due.
    pub fn is_nearly_due(&self) -> bool {
        let gc = self.scope().mc.gc_scope();
        gc.taken_since_collection() >= gc.collect_threshold() / 2
    }

    /// Collects before it is due, so that it doesn't have to happen while a script runs. Unlike
    /// [`Self::collect`] this keeps memory for what comes next.
    pub fn collect_early(&self) -> bool {
        unsafe { &*self.executor }.collect_early(self.scope())
    }

    /// Collects if that was asked for while scripts ran, and none runs any more. What Rust holds has to be rooted.
    pub fn script_ended(&self) {
        if self.collect_after_script.get() && unsafe { &*self.executor }.is_idle() {
            self.collect_after_script.set(false);
            self.collect();
        }
    }
}

pub(crate) unsafe fn JS_GC(cx: *mut root::JSContext, _reason: root::JS::GCReason) {
    Cx::from_raw(cx).collect();
}

/// Every collection is a full one.
pub(crate) unsafe fn PrepareForFullGC(_: *mut root::JSContext) {}

/// A script that asks for this through a function of the embedder's has to end first: see `Cx::script_ended`.
pub(crate) unsafe fn NonIncrementalGC(
    cx: *mut root::JSContext,
    _options: root::JS::GCOptions,
    _reason: root::JS::GCReason,
) {
    let cx = Cx::from_raw(cx);
    cx.collect_after_script.set(true);
    cx.script_ended();
}

pub(crate) unsafe fn JS_MaybeGC(cx: *mut root::JSContext) {
    let cx = Cx::from_raw(cx);
    let gc = cx.scope().mc.gc_scope();
    // As the engine's own policy: once the heap has grown by about what was live.
    if gc.taken_since_collection() > (gc.used() / 2).max(8 << 20) {
        cx.collect();
    }
}

pub(crate) unsafe fn JS_AddExtraGCRootsTracer(
    cx: *mut root::JSContext,
    traceOp: root::JSTraceDataOp,
    data: Data,
) -> bool {
    Cx::from_raw(cx).roots.tracers.borrow_mut().push((traceOp, data));
    true
}

pub(crate) unsafe fn AddRawValueRoot(
    cx: *mut root::JSContext,
    vp: *mut JSVal,
    _name: *const c_char,
) -> bool {
    Cx::from_raw(cx).roots.places.borrow_mut().push(vp);
    true
}

pub(crate) unsafe fn RemoveRawValueRoot(cx: *mut root::JSContext, vp: *mut JSVal) {
    let mut places = Cx::from_raw(cx).roots.places.borrow_mut();
    if let Some(i) = places.iter().rposition(|p| *p == vp) {
        places.swap_remove(i);
    }
}

pub(crate) unsafe fn HeapObjectWriteBarriers(
    _: *mut *mut root::JSObject,
    _: *mut root::JSObject,
    _: *mut root::JSObject,
) {
}

pub(crate) unsafe fn HeapStringWriteBarriers(
    _: *mut *mut root::JSString,
    _: *mut root::JSString,
    _: *mut root::JSString,
) {
}

pub(crate) unsafe fn HeapBigIntWriteBarriers(
    _: *mut *mut root::JS::BigInt,
    _: *mut root::JS::BigInt,
    _: *mut root::JS::BigInt,
) {
}

pub(crate) unsafe fn HeapScriptWriteBarriers(
    _: *mut *mut root::JSScript,
    _: *mut root::JSScript,
    _: *mut root::JSScript,
) {
}

pub(crate) unsafe fn HeapValueWriteBarriers(_: *mut JSVal, _: *const JSVal, _: *const JSVal) {}

pub(crate) unsafe fn CallValueTracer(
    trc: *mut root::JSTracer,
    valuep: *mut root::JS::Heap<JSVal>,
    _: *const c_char,
) {
    Tracer::value(trc, valuep.cast());
}

pub(crate) unsafe fn CallIdTracer(
    trc: *mut root::JSTracer,
    idp: *mut root::JS::Heap<root::jsid>,
    _: *const c_char,
) {
    Tracer::id(trc, idp.cast());
}

pub(crate) unsafe fn CallObjectTracer(
    trc: *mut root::JSTracer,
    objp: *mut root::JS::Heap<*mut root::JSObject>,
    _: *const c_char,
) {
    Tracer::object(trc, objp.cast());
}

pub(crate) unsafe fn CallStringTracer(
    trc: *mut root::JSTracer,
    strp: *mut root::JS::Heap<*mut root::JSString>,
    _: *const c_char,
) {
    Tracer::string(trc, strp.cast());
}

pub(crate) unsafe fn CallSymbolTracer(
    trc: *mut root::JSTracer,
    bip: *mut root::JS::Heap<*mut root::JS::Symbol>,
    _: *const c_char,
) {
    Tracer::symbol(trc, bip.cast());
}

pub(crate) unsafe fn CallBigIntTracer(
    trc: *mut root::JSTracer,
    bip: *mut root::JS::Heap<*mut root::JS::BigInt>,
    _: *const c_char,
) {
    Tracer::bigint(trc, bip.cast());
}

pub(crate) unsafe fn CallScriptTracer(
    trc: *mut root::JSTracer,
    scriptp: *mut root::JS::Heap<*mut root::JSScript>,
    _: *const c_char,
) {
    Script::trace(trc, *scriptp.cast::<*mut root::JSScript>());
}

pub(crate) unsafe fn CallFunctionTracer(
    trc: *mut root::JSTracer,
    funp: *mut root::JS::Heap<*mut root::JSFunction>,
    _: *const c_char,
) {
    // A `JSFunction*` is the address of its object.
    Tracer::object(trc, funp.cast());
}

pub(crate) unsafe fn CallObjectRootTracer(
    trc: *mut root::JSTracer,
    objp: *mut *mut root::JSObject,
    _: *const c_char,
) {
    Tracer::object(trc, objp);
}

pub(crate) unsafe fn CallUnbarrieredObjectTracer(
    trc: *mut root::JSTracer,
    objp: *mut *mut root::JSObject,
    _: *const c_char,
) {
    Tracer::object(trc, objp);
}

pub(crate) unsafe fn CallValueRootTracer(
    trc: *mut root::JSTracer,
    valp: *mut JSVal,
    _: *const c_char,
) {
    Tracer::value(trc, valp);
}

pub(crate) unsafe fn CallPropertyDescriptorTracer(
    trc: *mut root::JSTracer,
    desc: *mut root::JS::PropertyDescriptor,
) {
    Tracer::value(trc, &raw mut (*desc).value_);
    Tracer::object(trc, &raw mut (*desc).getter_);
    Tracer::object(trc, &raw mut (*desc).setter_);
}

pub(crate) unsafe fn TraceValueArray(
    trc: *mut root::JSTracer,
    length: usize,
    elements: *mut JSVal,
) {
    for i in 0..length {
        Tracer::value(trc, elements.add(i));
    }
}

