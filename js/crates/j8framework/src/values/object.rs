//! Objects.

use super::buffer::{ArgumentsMap, BufferData, ElementKind, ViewData};
use super::collection::{Collection, Shift};
use super::coroutine::{Coroutine, Settled, Waiters};
use super::function::{Bound, Closure, ClosureFn, Native, NativeClosure};
use super::host::{Host, HostData};
use super::iterator::{IterKind, IteratorHelper, IteratorState};
use super::primitive::{JsString, JsSymbol, RegExpData};
use super::property::{Property, Slot};
use crate::ValueKind;
use crate::{CellMut, CellRef, Collect, GcCell, GcSlot, Mutation, ScopeLocal};
use crate::{Key, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::ops::{Deref, DerefMut};

pub type JsObject<'scope> = ScopeLocal<'scope, Object<'scope>>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct ProxyData<'scope> {
    pub target: Option<JsObject<'scope>>,
    pub handler: Option<JsObject<'scope>>,
    pub callable: bool,
    pub constructor: bool,
}

/// The numbers of two kinds, for machine code. Those of the others come after the one before.
const KIND_MAP: u32 = 100;
const KIND_SET: u32 = 101;

#[derive(Debug, Default, Collect)]
#[collect(no_drop)]
// Machine code reads which it is, and where the entries of a map or set are.
#[repr(u32)]
pub enum ObjectKind<'scope> {
    #[default]
    Ordinary,
    Arguments(Option<ArgumentsMap<'scope>>),
    Error(Vec<crate::Captured>),
    Array,
    Function(Closure<'scope>),
    Native(Native),
    Bound(Box<Bound<'scope>>),
    Iterator(IteratorState<'scope>),
    Coroutine(Box<Coroutine<'scope>>),
    Promise {
        state: Settled<'scope>,
        waiters: Waiters<'scope>,
        /// Where an async function is, on its own promise: from when it waits for the first time until it is over.
        body: Option<Box<Coroutine<'scope>>>,
        handled: bool,
    },
    Resolver {
        promise: JsObject<'scope>,
        reject: bool,
        done: ScopeLocal<'scope, core::sync::atomic::AtomicBool>,
    },
    RegExp(RegExpData<'scope>),
    Primitive(Value<'scope>),
    Map(Box<Collection<'scope>>) = KIND_MAP,
    Set(Box<Collection<'scope>>) = KIND_SET,
    CollectionIterator {
        target: Option<JsObject<'scope>>,
        era: Option<JsObject<'scope>>,
        index: usize,
        kind: IterKind,
        set: bool,
    },
    /// See [`Collection`]: what a compaction or clear did to positions, and the era after it
    CollectionEra {
        #[collect(require_static)]
        shift: Shift,
        next: Option<JsObject<'scope>>,
    },
    NativeClosure(NativeClosure<'scope>),
    Proxy(ProxyData<'scope>),
    IteratorHelper(Box<IteratorHelper<'scope>>),
    WrappedIterator(crate::IterRecord<'scope>),
    /// What `JSON.rawJSON` gives: `JSON.stringify` writes its text as it is.
    RawJson,
    AsyncFromSyncIterator(crate::IterRecord<'scope>),
    ArrayBuffer(Box<BufferData>),
    Date(f64),
    Host(HostData<'scope>),
    /// A host object whose data belongs to it alone, and is reached without a borrow
    Embedded(Host<'scope>),
    /// A host object whose data is in the object itself: see [`Object::hosting`]
    Hosting,
    /// A host object with ordinary properties, some of which are made on demand
    Resolving {
        data: Host<'scope>,
        #[collect(require_static)]
        by: &'static dyn crate::Resolver,
    },
    /// A host object without properties of its own
    Exotic {
        data: Host<'scope>,
        #[collect(require_static)]
        by: &'static dyn crate::Exotic,
    },
    ModuleNamespace(Vec<(JsString<'scope>, crate::ResolvedBinding<'scope>)>),
    /// The namespace of the module with this number, which is evaluated when it is first asked for an export.
    DeferredNamespace(#[collect(require_static)] u32),
    WeakRef(crate::WeakTarget<'scope>),
    DisposableStack(Box<crate::Disposables<'scope>>),
    /// A `ShadowRealm`, with the number that marks the objects of its realm.
    ShadowRealm(#[collect(require_static)] u16),
    FinalizationRegistry {
        cleanup: Value<'scope>,
        cells: Vec<crate::RegistryCell<'scope>>,
    },
    RegExpStringIterator {
        matcher: JsObject<'scope>,
        string: JsString<'scope>,
        global: bool,
        unicode: bool,
        done: bool,
    },
    TypedArray(ElementKind, ViewData<'scope>),
    DataView(ViewData<'scope>),
    /// An ordinary object of this realm whose properties `make` defines when one of them is first asked for: see [`crate::Scope::make`].
    Unmade {
        realm: ScopeLocal<'scope, crate::Context<'scope>>,
        #[collect(require_static)]
        make: crate::Make,
    },
}

impl ObjectKind<'_> {
    pub(crate) fn has_ordinary_properties(&self) -> bool {
        !(matches!(
            self,
            ObjectKind::Proxy(_)
                | ObjectKind::Exotic { .. }
                | ObjectKind::Resolving { .. }
                | ObjectKind::Unmade { .. }
                | ObjectKind::Array
                | ObjectKind::TypedArray(..)
                | ObjectKind::ModuleNamespace(_)
                | ObjectKind::DeferredNamespace(_)
                | ObjectKind::Arguments(_)
        ) || matches!(self, ObjectKind::Primitive(v) if matches!(v.kind(), ValueKind::String(_))))
    }

    pub fn is_callable(&self) -> bool {
        if let ObjectKind::Exotic { by, .. } = self {
            return by.calls() != crate::Calls::No;
        }
        matches!(
            self,
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) | ObjectKind::Resolver { .. } | ObjectKind::NativeClosure(_) | ObjectKind::Proxy(ProxyData { callable: true, .. })
        )
    }
}

#[derive(Collect)]
#[collect(no_drop)]
#[expect(clippy::box_collection, reason = "boxed so an empty one is a single pointer (a Vec itself is three words)")]
pub struct Few<T>(Option<Box<Vec<T>>>);

impl<T> Default for Few<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> core::ops::Deref for Few<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.0.as_deref().map_or(&[], |v| v)
    }
}

impl<T> core::ops::DerefMut for Few<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0.as_deref_mut().map_or(&mut [], |v| v)
    }
}

impl<T> Few<T> {
    pub fn push(&mut self, t: T) {
        self.0.get_or_insert_default().push(t);
    }

    pub fn remove(&mut self, i: usize) -> T {
        self.0.as_mut().expect("an index into a non-empty list").remove(i)
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        if let Some(v) = &mut self.0 {
            v.retain(keep);
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        self.0.as_mut()?.pop()
    }
}

impl<T> From<Vec<T>> for Few<T> {
    fn from(v: Vec<T>) -> Self {
        Self((!v.is_empty()).then(|| Box::new(v)))
    }
}

#[derive(Default)]
pub struct ObjectData<'scope> {
    pub kind: ObjectKind<'scope>,
    pub capacity: usize,
    pub elements: Vec<Value<'scope>>,
    pub symbols: Few<(JsSymbol<'scope>, Property<'scope>)>,
    pub privates: Few<(JsSymbol<'scope>, Property<'scope>)>,
    pub proto: Option<JsObject<'scope>>,
    pub sparse_length: u32,
    pub non_extensible: bool,
    pub length_readonly: bool,
}

impl<'scope> ObjectData<'scope> {
    #[inline]
    pub fn ordinary(mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>, capacity: usize) -> JsObject<'scope> {
        Self::unit(mc, proto, None, crate::Props::with_capacity(mc, capacity), Class::ORDINARY | Class::PLAIN | Class::UNIT_ORDINARY)
    }

    /// An array without elements.
    #[inline]
    pub fn array(mc: &Mutation<'scope>, proto: JsObject<'scope>) -> JsObject<'scope> {
        Self::unit(mc, Some(proto), None, crate::Props::default(), Class::of(&ObjectKind::Array) | Class::UNIT_DERIVED)
    }

    /// A function of a script, without properties.
    #[inline]
    pub fn function(mc: &Mutation<'scope>, proto: JsObject<'scope>, closure: Closure<'scope>) -> JsObject<'scope> {
        let class = Class::of(&ObjectKind::Function(closure)) | Class::UNIT_DERIVED;
        Self::unit(mc, Some(proto), Some(Fast::closure(mc, closure)), crate::Props::default(), class)
    }

    /// An object that has no state beside `call` (see [`Class::unit`]).
    #[inline]
    fn unit(mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>, call: Option<ScopeLocal<'scope, crate::Erased>>, props: crate::Props<'scope>, class: u8) -> JsObject<'scope> {
        mc.alloc_shareable(Object {
            proto: GcSlot::from(proto),
            call: GcSlot::from(call),
            props,
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(class),
            flags: crate::IsoCell::new(0),
            owner: crate::IsoCell::new(mc.owner()),
            sparse_length: crate::IsoCell::new(0),
            data: GcCell::empty(),
        })
    }

    pub fn alloc(self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        let Self { kind, capacity, elements, symbols, privates, proto, sparse_length, non_extensible, length_readonly } = self;
        let state = ObjectState { kind, symbols, privates, root: crate::HandleSlot::default() };
        let unit = Class::unit(&state);
        let class = Class::of(&state.kind) | unit.unwrap_or(0) | if state.symbols.is_empty() { 0 } else { Class::SYMBOLS };
        let call = Object::call_of(mc, &state.kind);
        let o = mc.alloc_shareable(Object {
            proto: GcSlot::from(proto),
            call: GcSlot::from(call),
            props: crate::Props::with_capacity(mc, capacity),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(class),
            flags: crate::IsoCell::new(Object::first_flags(non_extensible, length_readonly)),
            owner: crate::IsoCell::new(mc.owner()),
            sparse_length: crate::IsoCell::new(sparse_length),
            data: if unit.is_some() { GcCell::empty() } else { GcCell::new(mc, state) },
        });
        if !elements.is_empty() {
            o.elements.replace(mc, &elements);
        }
        o
    }
}

#[derive(Default, Collect)]
#[collect(owns = has_memory)]
pub struct ObjectState<'scope> {
    pub kind: ObjectKind<'scope>,
    pub symbols: Few<(JsSymbol<'scope>, Property<'scope>)>,
    pub privates: Few<(JsSymbol<'scope>, Property<'scope>)>,
    /// The shape that objects with this one as their prototype start from: see [`Object::root_shape`].
    root: crate::HandleSlot<'scope, crate::Shape<'scope>>,
}

impl ObjectKind<'_> {
    pub(crate) const MAP: u32 = KIND_MAP;
    pub(crate) const SET: u32 = KIND_SET;
    /// How far after the number of the kind the [`Collection`]'s address is: the number is first, then comes what the kind has, as in C.
    pub(crate) const COLLECTION: usize = size_of::<usize>();
}

impl<'scope> ObjectState<'scope> {
    /// Whether there is anything to give back when it goes.
    fn has_memory(&self) -> bool {
        fn is_plain<T>(_: &T) -> bool {
            !core::mem::needs_drop::<T>()
        }
        let is_plain = match &self.kind {
            ObjectKind::Ordinary | ObjectKind::Array | ObjectKind::Hosting | ObjectKind::Date(_) => true,
            ObjectKind::Function(f) => is_plain(f),
            ObjectKind::Native(f) => is_plain(f),
            ObjectKind::Primitive(v) => is_plain(v),
            ObjectKind::Iterator(i) => is_plain(i),
            ObjectKind::TypedArray(_, v) | ObjectKind::DataView(v) => is_plain(v),
            ObjectKind::Promise { state, waiters, body, .. } => is_plain(state) && !waiters.has_memory() && body.is_none(),
            _ => false,
        };
        !is_plain || self.symbols.0.is_some() || self.privates.0.is_some()
    }

    pub fn get_own_symbol(&self, key: JsSymbol<'scope>) -> Option<Property<'scope>> {
        self.symbols.iter().find_map(|&(k, p)| ScopeLocal::ptr_eq(k, key).then_some(p))
    }

    pub fn define_symbol(&mut self, key: JsSymbol<'scope>, prop: Property<'scope>) {
        match self.symbols.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
            Some((_, p)) => *p = prop,
            None => self.symbols.push((key, prop)),
        }
    }
}

impl fmt::Debug for ObjectState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            ObjectKind::Ordinary | ObjectKind::Unmade { .. } | ObjectKind::RawJson | ObjectKind::Arguments(_) | ObjectKind::CollectionEra { .. } => "Object",
            ObjectKind::Error(_) => "Error",
            ObjectKind::Array => "Array",
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) | ObjectKind::Resolver { .. } | ObjectKind::NativeClosure(_) => "Function",
            ObjectKind::Proxy(_) => "Proxy",
            ObjectKind::ArrayBuffer(_) => "ArrayBuffer",
            ObjectKind::Date(_) => "Date",
            ObjectKind::Host(_) | ObjectKind::Embedded(_) | ObjectKind::Hosting | ObjectKind::Resolving { .. } | ObjectKind::Exotic { .. } => "Host",
            ObjectKind::ModuleNamespace(_) | ObjectKind::DeferredNamespace(_) => "Module",
            ObjectKind::WeakRef(_) => "WeakRef",
            ObjectKind::DisposableStack(_) => "DisposableStack",
            ObjectKind::ShadowRealm(_) => "ShadowRealm",
            ObjectKind::FinalizationRegistry { .. } => "FinalizationRegistry",
            ObjectKind::RegExpStringIterator { .. } => "RegExp String Iterator",
            ObjectKind::TypedArray(..) => "TypedArray",
            ObjectKind::DataView(_) => "DataView",
            ObjectKind::Iterator(_) | ObjectKind::CollectionIterator { .. } | ObjectKind::IteratorHelper(_) | ObjectKind::WrappedIterator(_) | ObjectKind::AsyncFromSyncIterator(_) => "Iterator",
            ObjectKind::Coroutine(_) => "Generator",
            ObjectKind::Promise { .. } => "Promise",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Primitive(_) => "Primitive",
            ObjectKind::Map(_) => "Map",
            ObjectKind::Set(_) => "Set",
        };
        f.write_str(kind)
    }
}

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct RegExpShared<'scope>(ScopeLocal<'scope, FastCell<RegExpData<'scope>>>);

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum FastKind {
    Closure,
    Native,
    RegExp,
    Bound,
    Host,
}

/// What an object does when it is called, or the pattern it is: at [`Object::call`], where only the kind is known. Most are functions of scripts, so each
/// has the size of what it is.
#[repr(C)]
struct FastCell<T> {
    kind: FastKind,
    data: T,
}

unsafe impl<T: crate::Trace> crate::Trace for FastCell<T> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.data.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.data.relocate(t);
    }
}

/// The function of a bound function without arguments of its own, and the `this` for it.
#[derive(Collect)]
#[collect(no_drop)]
struct BoundStart<'scope> {
    target: Value<'scope>,
    this: Value<'scope>,
}

/// A native closure of the embedder, and its first slots.
#[derive(Collect)]
#[collect(no_drop)]
struct HostStart<'scope> {
    #[collect(require_static)]
    f: ClosureFn,
    #[collect(require_static)]
    constant: bool,
    #[collect(require_static)]
    quiet: Option<crate::QuietFn>,
    first: [Value<'scope>; 2],
}

/// A [`FastCell`], by its kind.
#[derive(Clone, Copy)]
enum Fast<'scope> {
    Closure(&'scope Closure<'scope>),
    Native(&'scope Native),
    RegExp(&'scope RegExpData<'scope>),
    Bound(&'scope BoundStart<'scope>),
    Host(&'scope HostStart<'scope>),
}

impl<'scope> Fast<'scope> {
    #[inline]
    fn alloc<T: crate::Trace + 'scope>(mc: &Mutation<'scope>, kind: FastKind, data: T) -> ScopeLocal<'scope, crate::Erased> {
        crate::erase(mc.alloc(FastCell { kind, data }))
    }

    #[inline]
    fn closure(mc: &Mutation<'scope>, c: Closure<'scope>) -> ScopeLocal<'scope, crate::Erased> {
        Self::alloc(mc, FastKind::Closure, c)
    }

    /// # Safety
    /// `call` is of an object's [`Object::call`].
    #[inline]
    unsafe fn of(call: ScopeLocal<'scope, crate::Erased>) -> Self {
        /// # Safety
        /// `p` is that of a cell with a `T`, which lasts for `'a`.
        #[inline]
        unsafe fn data<'a, T: 'a>(p: *const FastKind) -> &'a T {
            // SAFETY: by the contract. Only what the cell has is referred to.
            unsafe { &(*p.cast::<FastCell<T>>()).data }
        }
        let p = call.as_ptr().cast::<FastKind>();
        // SAFETY: the kind is the first in each of the cells, and says which one it is.
        unsafe {
            match *p {
                FastKind::Closure => Self::Closure(data(p)),
                FastKind::Native => Self::Native(data(p)),
                FastKind::RegExp => Self::RegExp(data(p)),
                FastKind::Bound => Self::Bound(data(p)),
                FastKind::Host => Self::Host(data(p)),
            }
        }
    }
}

struct Class;

impl Class {
    const ARRAY: u8 = 1;
    const ORDINARY: u8 = 1 << 1;
    const PLAIN: u8 = 1 << 2;
    const CALLABLE: u8 = 1 << 3;
    const SYMBOLS: u8 = 1 << 6;
    const WIDE: u8 = 1 << 7;
    const UNIT_SHIFT: u32 = 4;
    const UNIT_MASK: u8 = 0b11 << Self::UNIT_SHIFT;
    const UNIT_ORDINARY: u8 = 1 << Self::UNIT_SHIFT;
    const UNIT_ERROR: u8 = 2 << Self::UNIT_SHIFT;
    const UNIT_DERIVED: u8 = 3 << Self::UNIT_SHIFT;

    fn unit(state: &ObjectState<'_>) -> Option<u8> {
        if !state.symbols.is_empty() || !state.privates.is_empty() {
            return None;
        }
        match &state.kind {
            ObjectKind::Ordinary => Some(Self::UNIT_ORDINARY),
            ObjectKind::Error(frames) if frames.is_empty() => Some(Self::UNIT_ERROR),
            ObjectKind::Array | ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::RegExp(_) => Some(Self::UNIT_DERIVED),
            _ => None,
        }
    }

    fn unit_state<'scope>(class: u8, fast: Option<Fast<'scope>>) -> ObjectState<'scope> {
        let kind = match (class & Self::UNIT_MASK, fast) {
            (Self::UNIT_ERROR, _) => ObjectKind::Error(Vec::new()),
            (Self::UNIT_DERIVED, Some(Fast::Closure(c))) => ObjectKind::Function(*c),
            (Self::UNIT_DERIVED, Some(Fast::Native(n))) => ObjectKind::Native(*n),
            (Self::UNIT_DERIVED, Some(Fast::RegExp(r))) => ObjectKind::RegExp(*r),
            (Self::UNIT_DERIVED, None) => ObjectKind::Array,
            _ => ObjectKind::Ordinary,
        };
        ObjectState { kind, ..ObjectState::default() }
    }

    fn of(kind: &ObjectKind<'_>) -> u8 {
        let bit = |b: bool, v: u8| if b { v } else { 0 };
        bit(matches!(kind, ObjectKind::Array), Self::ARRAY)
            | bit(kind.has_ordinary_properties(), Self::ORDINARY)
            | bit(!matches!(kind, ObjectKind::Proxy(_) | ObjectKind::Exotic { .. } | ObjectKind::Unmade { .. } | ObjectKind::TypedArray(..) | ObjectKind::ModuleNamespace(_) | ObjectKind::DeferredNamespace(_)), Self::PLAIN)
            | bit(kind.is_callable(), Self::CALLABLE)
    }
}

#[crate::heap]
#[repr(C)]
pub struct Object<'scope> {
    #[mutable(set = write_proto)]
    proto: Option<JsObject<'scope>>,
    sparse_length: crate::IsoCell<u32>,
    class: crate::IsoCell<u8>,
    flags: crate::IsoCell<u8>,
    owner: crate::IsoCell<u16>,
    props: crate::Props<'scope>,
    /// A [`FastCell`].
    call: GcSlot<'scope, crate::Erased>,
    elements: crate::ValueArray<'scope>,
    data: GcCell<'scope, ObjectState<'scope>>,
}

/// Data of an embedder that is part of an object's memory, see [`Object::hosting`]. It only refers to what the heap knows through `trace`.
///
/// # Safety
/// As for [`crate::Trace`]. The thread that called for the collection does the tracing and dropping.
pub unsafe trait InObject: Send + Sync + 'static {
    fn trace(&self, o: &Object<'_>, t: &mut crate::Tracer<'_>);

    fn relocate(&mut self, o: &Object<'_>, t: &mut crate::Tracer<'_>);

    /// The object is garbage. What it refers to may be gone already.
    fn release(&mut self, o: &Object<'_>);
}

#[repr(C)]
struct Hosting<'scope, H: InObject> {
    object: Object<'scope>,
    host: H,
}

unsafe impl<H: InObject> crate::Trace for Hosting<'_, H> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        if !t.leave_to_caller() {
            self.object.trace(t);
            self.host.trace(&self.object, t);
        }
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        if !t.leave_to_caller() {
            self.object.relocate(t);
            self.host.relocate(&self.object, t);
        }
    }
}

impl<H: InObject> Drop for Hosting<'_, H> {
    fn drop(&mut self) {
        self.host.release(&self.object);
    }
}

// Everything on the heap leads back to an object, so this is where proving `Send` and `Sync` of any of it ends: left to the compiler, each proof walks
// the whole graph of types again, which took it minutes. The fields are checked below, as it would.
unsafe impl Send for Object<'_> {}

unsafe impl Sync for Object<'_> {}

const _: () = {
    const fn shared<'scope, T: Send + Sync>(_: for<'o> fn(&'o Object<'scope>) -> &'o T) {}
    shared(|o| &o.proto);
    shared(|o| &o.call);
    shared(|o| &o.props);
    shared(|o| &o.elements);
    shared(|o| &o.data);
    shared(|o| &o.sparse_length);
    shared(|o| &o.class);
    shared(|o| &o.flags);
    shared(|o| &o.owner);
};

#[cfg(all(target_os = "linux", feature = "crossheap"))]
impl Object<'_> {
    fn field_edges<T: paragc::Shared>(_: fn(&Self) -> &T, map: &mut paragc::EdgeMap, at: u32, offset: usize) {
        T::edges(map, at + paragc::EdgeMap::offset(offset));
    }
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl paragc::Shared for Object<'_> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        use core::mem::offset_of;
        Self::field_edges(|o| &o.proto, map, at, offset_of!(Object<'static>, proto));
        Self::field_edges(|o| &o.call, map, at, offset_of!(Object<'static>, call));
        Self::field_edges(|o| &o.props, map, at, offset_of!(Object<'static>, props));
        Self::field_edges(|o| &o.elements, map, at, offset_of!(Object<'static>, elements));
        Self::field_edges(|o| &o.data, map, at, offset_of!(Object<'static>, data));
    }

    fn shareable(&self) -> bool {
        let class = self.class.get();
        let unit = class & Class::UNIT_MASK;
        let plain = class & (Class::PLAIN | Class::CALLABLE | Class::SYMBOLS) == Class::PLAIN;
        let kind = (class & Class::ARRAY == 0 && unit == Class::UNIT_ORDINARY) || (class & Class::ARRAY != 0 && unit == Class::UNIT_DERIVED);
        plain && kind && self.call.get().is_none() && !self.data.has_value() && !self.props.is_dict()
    }
}

const _: () = assert!(!core::mem::needs_drop::<Object<'static>>(), "objects need no destructor: sweeping skips them");

#[cfg(feature = "whole")]
const _: () = assert!(core::mem::size_of::<Object<'static>>() == 96);
#[cfg(not(feature = "whole"))]
const _: () = assert!(core::mem::size_of::<Object<'static>>() == 176);

#[cfg(not(feature = "whole"))]
const _: () = assert!(core::mem::offset_of!(Object<'static>, proto) == 0);

#[cfg(not(feature = "whole"))]
const _: () = assert!(core::mem::offset_of!(Object<'static>, elements) == 136);

#[cfg(not(feature = "whole"))]
const _: () = assert!(core::mem::offset_of!(Object<'static>, sparse_length) == 192);

#[cfg(not(feature = "whole"))]
const _: () = assert!(core::mem::offset_of!(Object<'static>, class) == 196);

const _: () = assert!(Class::ARRAY == 1, "compiled code tests the array bit as bit 32 of the word at the sparse length");

const _: () = assert!(Object::FLAGS_OFFSET == Object::CLASS_OFFSET + 1, "compiled code reads both at once");

impl fmt::Debug for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.props.entries().into_iter().map(|(k, _)| k)).finish()?;
        fmt::Debug::fmt(&self.data, f)
    }
}

pub struct ObjRef<'a, 'scope> {
    obj: &'a Object<'scope>,
    data: core::cell::OnceCell<CellRef<'a, ObjectState<'scope>>>,
    /// What stands for the state of an object that has none. It is large, so it is made where it stays.
    unit: core::cell::OnceCell<core::mem::ManuallyDrop<ObjectState<'scope>>>,
}

impl<'scope> Deref for ObjRef<'_, 'scope> {
    type Target = ObjectState<'scope>;

    fn deref(&self) -> &ObjectState<'scope> {
        if let Some(data) = self.data.get() {
            return data;
        }
        if self.unit.get().is_none() && self.obj.data.has_value() {
            return self.data.get_or_init(|| self.obj.data.borrow());
        }
        self.unit.get_or_init(|| core::mem::ManuallyDrop::new(self.obj.unit_state()))
    }
}

pub struct ObjMut<'a, 'scope> {
    obj: &'a Object<'scope>,
    mc: &'a Mutation<'scope>,
    data: core::cell::OnceCell<CellMut<'a, ObjectState<'scope>>>,
}

impl<'scope> ObjMut<'_, 'scope> {
    fn cell(&self) -> &CellMut<'_, ObjectState<'scope>> {
        self.data.get_or_init(|| {
            self.obj.data.try_borrow_mut_or(self.mc, || self.obj.unit_state()).expect("object state already borrowed")
        })
    }
}

impl<'scope> Deref for ObjMut<'_, 'scope> {
    type Target = ObjectState<'scope>;

    fn deref(&self) -> &ObjectState<'scope> {
        self.cell()
    }
}

impl<'scope> DerefMut for ObjMut<'_, 'scope> {
    fn deref_mut(&mut self) -> &mut ObjectState<'scope> {
        self.cell();
        self.data.get_mut().expect("just borrowed")
    }
}

impl Drop for ObjMut<'_, '_> {
    fn drop(&mut self) {
        if let Some(d) = self.data.take() {
            let old = self.obj.class();
            let new = Class::of(&d.kind) | (old & Class::WIDE) | if d.symbols.is_empty() { 0 } else { Class::SYMBOLS };
            self.obj.class.set(new);
            if old & Class::PLAIN != 0 && new & Class::PLAIN == 0 {
                self.obj.props.part(self.mc, &self.obj.root(self.mc));
            }
            if (old ^ new) & !(Class::WIDE | Class::SYMBOLS) != 0 {
                self.obj.bump_if_watched();
                self.obj.note_change();
            }
            if (old | new) & Class::SYMBOLS != 0 {
                self.obj.note_change();
            }
            let call = Object::call_of(self.mc, &d.kind);
            drop(d);
            if call.is_some() || self.obj.call.get().is_some() {
                self.obj.call.set(self.mc.gc_scope(), call);
            }
        }
    }
}

impl<'a, 'scope> ObjRef<'a, 'scope> {
    pub fn object(&self) -> &'a Object<'scope> {
        self.obj
    }
}

impl<'a, 'scope> ObjMut<'a, 'scope> {
    pub fn object(&self) -> &'a Object<'scope> {
        self.obj
    }
}

impl<'scope> ObjRef<'_, 'scope> {
    pub(crate) fn own_slot(&self, mc: &Mutation<'scope>, key: Key<'_, 'scope>) -> Option<Property<'scope>> {
        match key {
            Key::Str(k) => self.obj.own_str(mc, k),
            Key::Sym(s) => self.get_own_symbol(s),
        }
    }
}

impl<'scope> ObjMut<'_, 'scope> {
    pub fn store(&mut self, key: Key<'_, 'scope>, prop: Property<'scope>) {
        match key {
            Key::Sym(s) => self.deref_mut().define_symbol(s, prop),
            Key::Str(k) => self.obj.store_str(self.mc, k, prop),
        }
    }

    pub(crate) fn unstore(&mut self, key: Key<'_, 'scope>) {
        match key {
            Key::Sym(s) => self.deref_mut().symbols.retain(|(k, _)| !ScopeLocal::ptr_eq(*k, s)),
            Key::Str(k) => self.obj.unstore_str(self.mc, k),
        }
    }

    pub(crate) fn ordinary_put(&mut self, key: Key<'_, 'scope>, value: Value<'scope>) -> Option<bool> {
        if !self.obj.has_ordinary_properties() {
            return None;
        }
        match key {
            Key::Str(k) => self.obj.put_str(self.mc, k, value),
            Key::Sym(s) => {
                let non_extensible = self.obj.non_extensible();
                let d: &mut ObjectState<'scope> = self;
                match d.symbols.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, s)).map(|(_, p)| (p.writable, &mut p.slot)) {
                    Some((true, Slot::Data(v))) => {
                        *v = value;
                        Some(true)
                    }
                    Some((false, Slot::Data(_))) => Some(false),
                    Some(_) => None,
                    None if non_extensible => Some(false),
                    None => {
                        d.define_symbol(s, Property::data(value));
                        Some(true)
                    }
                }
            }
        }
    }
}

impl<'scope> Object<'scope> {
    /// Where the reference to an [`ObjectState`] is, and, from what that refers to, the number of its kind.
    pub(crate) const STATE_OFFSET: usize = core::mem::offset_of!(Object<'static>, data) + GcCell::<ObjectState<'static>>::SNAP;
    pub(crate) const KIND_OFFSET: usize = GcCell::<ObjectState<'static>>::VALUE + core::mem::offset_of!(ObjectState<'static>, kind);
    pub(crate) const FLAGS_OFFSET: usize = core::mem::offset_of!(Object<'static>, flags);
    pub(crate) const PROTO_OFFSET: usize = core::mem::offset_of!(Object<'static>, proto);
    pub(crate) const CALL_OFFSET: usize = core::mem::offset_of!(Object<'static>, call);
    pub(crate) const PROPS_OFFSET: usize = core::mem::offset_of!(Object<'static>, props);
    pub(crate) const ROOT_OFFSET: usize = GcCell::<ObjectState<'static>>::VALUE + core::mem::offset_of!(ObjectState<'static>, root);
    pub(crate) const OWNER_OFFSET: usize = core::mem::offset_of!(Object<'static>, owner);
    pub(crate) const CLASS_OFFSET: usize = core::mem::offset_of!(Object<'static>, class);
    pub(crate) const PLAIN_BIT: u8 = Class::PLAIN;
    pub(crate) const ORDINARY_BIT: u8 = Class::ORDINARY;
    pub(crate) const ARRAY_BIT: u8 = Class::ARRAY;
    pub(crate) const SYMBOLS_BIT: u8 = Class::SYMBOLS;
    pub(crate) const CALLABLE_BIT: u8 = Class::CALLABLE;
    pub const FAST_NATIVE_TAG: u8 = FastKind::Native as u8;
    pub(crate) const FAST_BOUND_TAG: u8 = FastKind::Bound as u8;
    pub const FAST_NATIVE_FN: usize = core::mem::offset_of!(FastCell<Native>, data) + core::mem::offset_of!(Native, f);
    pub(crate) const FAST_CLOSURE_TAG: u8 = FastKind::Closure as u8;
    pub(crate) const FAST_CLOSURE: usize = core::mem::offset_of!(FastCell<Closure<'static>>, data);
    pub(crate) const FAST_BOUND: [usize; 2] = {
        let data = core::mem::offset_of!(FastCell<BoundStart<'static>>, data);
        [data + core::mem::offset_of!(BoundStart<'static>, target), data + core::mem::offset_of!(BoundStart<'static>, this)]
    };

    pub fn borrow(&self) -> ObjRef<'_, 'scope> {
        ObjRef { obj: self, data: core::cell::OnceCell::new(), unit: core::cell::OnceCell::new() }
    }

    /// An ordinary object of `owner` with `host` in the same block of memory.
    pub fn hosting<H: InObject>(mc: &Mutation<'scope>, owner: u16, proto: Option<JsObject<'scope>>, host: H) -> JsObject<'scope> {
        let object = Object {
            proto: GcSlot::from(proto),
            call: GcSlot::default(),
            props: crate::Props::default(),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(Class::of(&ObjectKind::Hosting)),
            flags: crate::IsoCell::new(Self::FLAG_HOSTING),
            owner: crate::IsoCell::new(owner),
            sparse_length: crate::IsoCell::new(0),
            data: GcCell::empty(),
        };
        const { assert!(core::mem::offset_of!(Hosting<'static, H>, host) == size_of::<Self>(), "data starts right after the object") };
        let o = mc.alloc(Hosting { object, host });
        // SAFETY: the object is the first field, and the collector goes by the header, which knows the whole
        unsafe { ScopeLocal::from_raw(o.as_ptr().cast()) }
    }

    /// Has the first elements of this array on their way to the processor, if they are objects. A loop over them mostly looks at objects that nobody
    /// looked at for a while, one after the other, and each would be waited for alone: this way the waits overlap.
    pub fn ahead(&self) {
        /// More would push each other out again.
        const MOST: usize = 64;
        let first = self.elements.piece(0);
        let first = &first[..first.len().min(MOST)];
        if first.len() < 2 {
            return;
        }
        let objects = || first.iter().map_while(|cell| cell.get().as_object());
        for o in objects() {
            let at = ScopeLocal::as_ptr(o).cast::<u8>();
            crate::storage::ahead(at.wrapping_add(Self::PROPS_OFFSET));
        }
        for o in objects() {
            if let Some(at) = o.props.store_address() {
                crate::storage::ahead(at);
            }
        }
    }

    /// The same for the objects after the first of `elements`, which a loop has come to: it looks at the one after the next first of all at the object
    /// itself, whose properties come once that is there.
    pub fn ahead_of(elements: &[Value<'_>]) {
        if let Some(o) = elements.get(2).and_then(|v| v.as_object()) {
            crate::storage::ahead(ScopeLocal::as_ptr(o).cast::<u8>().wrapping_add(Self::PROPS_OFFSET));
        }
        if let Some(at) = elements.get(1).and_then(|v| v.as_object()).and_then(|o| o.props.store_address()) {
            crate::storage::ahead(at);
        }
    }

    #[inline]
    pub fn is_hosting(&self) -> bool {
        self.flags() & Self::FLAG_HOSTING != 0
    }

    /// Where the data is that [`Object::hosting`] put into this object, if it was made so.
    #[inline]
    pub fn hosted(&self) -> Option<core::ptr::NonNull<()>> {
        // Data starts right after the object, whatever its type: see `Hosting`.
        self.is_hosting().then(|| core::ptr::NonNull::from(self).cast::<u8>()).map(|p| unsafe { p.add(size_of::<Self>()) }.cast())
    }

    /// The data that belongs to this object alone, if it has any, without noting a borrow: see [`GcCell::peek`].
    ///
    /// # Safety
    /// As for [`GcCell::peek`].
    #[inline]
    pub unsafe fn peek_host(&self) -> Option<&crate::Host<'scope>> {
        match &unsafe { self.data.peek() }?.kind {
            ObjectKind::Embedded(data) | ObjectKind::Resolving { data, .. } | ObjectKind::Exotic { data, .. } => Some(data),
            _ => None,
        }
    }

    pub fn try_borrow(&self) -> Option<ObjRef<'_, 'scope>> {
        let r = self.borrow();
        if self.data.has_value() {
            let _ = r.data.set(self.data.try_borrow()?);
        } else {
            let _ = r.unit.set(core::mem::ManuallyDrop::new(self.unit_state()));
        }
        Some(r)
    }

    fn unit_state(&self) -> ObjectState<'scope> {
        if self.is_hosting() {
            return ObjectState { kind: ObjectKind::Hosting, ..ObjectState::default() };
        }
        Class::unit_state(self.class(), self.fast())
    }

    /// Which of [`crate::Scope::OBJECT_TEXTS`] says of what kind this is, unless it is a proxy.
    pub fn kind_text(&self) -> Option<usize> {
        if self.is_array() {
            return Some(0);
        }
        let of = |kind: &ObjectKind<'scope>| match kind {
            ObjectKind::Proxy(_) => None,
            ObjectKind::Array => Some(0),
            ObjectKind::Arguments(_) => Some(1),
            k if k.is_callable() => Some(2),
            ObjectKind::Error(_) => Some(3),
            ObjectKind::Primitive(v) => Some(match v.kind() {
                ValueKind::Bool(_) => 4,
                ValueKind::Number(_) => 5,
                ValueKind::String(_) => 6,
                _ => 9,
            }),
            ObjectKind::RegExp(_) => Some(7),
            ObjectKind::Date(_) => Some(8),
            _ => Some(9),
        };
        // SAFETY: nothing here runs a script, collects or changes the object.
        match unsafe { self.peek_kind() } {
            Some(kind) => of(kind),
            None if self.is_callable() => Some(2),
            None => of(&self.unit_state().kind),
        }
    }

    /// What kind of object this is, unless that is one without a state of its own (an array, a function…).
    ///
    /// # Safety
    /// As for [`GcCell::peek`].
    #[inline]
    pub(crate) unsafe fn peek_kind(&self) -> Option<&ObjectKind<'scope>> {
        // SAFETY: the caller promises the same.
        unsafe { self.data.peek() }.map(|state| &state.kind)
    }

    /// Whether private fields are among the properties, as those of most objects are: others have them in [`ObjectState::privates`].
    #[inline]
    pub(crate) fn has_private_slots(&self) -> bool {
        self.has_ordinary_properties() && self.is_plain()
    }

    /// The value of private field `key`, unless there is none or it belongs to an accessor.
    #[inline]
    pub fn private_field(&self, key: JsSymbol<'scope>) -> Option<Value<'scope>> {
        if let Some(slot) = self.private_slot(key) {
            return match self.props.slot(slot) {
                Slot::Data(v) => Some(v),
                Slot::Accessor { .. } => None,
            };
        }
        // SAFETY: nothing here runs a script, collects or changes the object.
        let state = unsafe { self.data.peek() }?;
        match state.privates.iter().find(|(k, _)| ScopeLocal::ptr_eq(*k, key))?.1.slot {
            Slot::Data(v) => Some(v),
            Slot::Accessor { .. } => None,
        }
    }

    /// Which of the properties private field `key` is, if it is one.
    #[inline]
    pub(crate) fn private_slot(&self, key: JsSymbol<'scope>) -> Option<usize> {
        if self.has_private_slots() { self.props.position(key.description.as_deref()?) } else { None }
    }

    /// Changes private field `key`, if there is one that can be: what [`Self::borrow_mut`] keeps up to date for others stays as it is.
    #[inline]
    pub fn set_private_field(&self, mc: &Mutation<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> bool {
        if let Some(slot) = self.private_slot(key) {
            self.props.set_slot(mc, slot, Slot::Data(value));
            return true;
        }
        if !self.data.has_value() {
            return false;
        }
        let mut state = self.data.try_borrow_mut_or(mc, || self.unit_state()).expect("object state already borrowed");
        match state.privates.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
            Some((_, Property { slot: Slot::Data(v), writable: true, .. })) => *v = value,
            _ => return false,
        }
        true
    }

    /// Reads the state of a generator or an async function.
    #[inline]
    pub fn on_coroutine<T>(&self, read: impl FnOnce(&crate::Coroutine<'scope>) -> T) -> Option<T> {
        if !self.data.has_value() {
            return None;
        }
        match &self.data.borrow().kind {
            ObjectKind::Coroutine(c) | ObjectKind::Promise { body: Some(c), .. } => Some(read(c)),
            _ => None,
        }
    }

    /// Changes the state of a generator or an async function: what [`Self::borrow_mut`] keeps up to date for others stays as it is.
    #[inline]
    pub fn on_coroutine_mut<T>(&self, mc: &Mutation<'scope>, write: impl FnOnce(&mut crate::Coroutine<'scope>) -> T) -> Option<T> {
        if !self.data.has_value() {
            return None;
        }
        match &mut self.data.try_borrow_mut_or(mc, || self.unit_state()).expect("object state already borrowed").kind {
            ObjectKind::Coroutine(c) | ObjectKind::Promise { body: Some(c), .. } => Some(write(c)),
            _ => None,
        }
    }

    /// What `read` finds in the kind of an object that has a state of its own, as a map or an iterator: `None` for others.
    #[inline]
    pub fn on_kind<T>(&self, read: impl FnOnce(&ObjectKind<'scope>) -> T) -> Option<T> {
        self.data.has_value().then(|| read(&self.data.borrow().kind))
    }

    /// Changes what is in the kind of an object that has a state of its own, as a map or an iterator: what kind it is stays, and so does what
    /// [`Self::borrow_mut`] keeps up to date for others.
    #[inline]
    pub fn on_kind_mut<T>(&self, mc: &Mutation<'scope>, write: impl FnOnce(&mut ObjectKind<'scope>) -> T) -> T {
        write(&mut self.data.try_borrow_mut_or(mc, || self.unit_state()).expect("object state already borrowed").kind)
    }

    pub fn borrow_mut<'a>(&'a self, mc: &'a Mutation<'scope>) -> ObjMut<'a, 'scope> {
        ObjMut { obj: self, mc, data: core::cell::OnceCell::new() }
    }

    fn call_of(mc: &Mutation<'scope>, kind: &ObjectKind<'scope>) -> Option<ScopeLocal<'scope, crate::Erased>> {
        match kind {
            ObjectKind::Function(c) => Some(Fast::closure(mc, *c)),
            ObjectKind::Native(n) => Some(Fast::alloc(mc, FastKind::Native, *n)),
            ObjectKind::RegExp(r) => Some(Fast::alloc(mc, FastKind::RegExp, *r)),
            // The embedder's have this many. They are made once and called often, those of promises the other way round.
            ObjectKind::NativeClosure(NativeClosure { f, slots, constant, quiet, .. }) if slots.len() >= 5 => Some(Fast::alloc(mc, FastKind::Host, HostStart { f: *f, constant: *constant, quiet: *quiet, first: [slots[0], slots[1]] })),
            ObjectKind::Bound(b) if b.args.is_empty() => Some(Fast::alloc(mc, FastKind::Bound, BoundStart { target: b.target, this: b.this })),
            _ => None,
        }
    }

    #[inline]
    fn fast(&self) -> Option<Fast<'scope>> {
        // SAFETY: it is this object's.
        self.call.get().map(|call| unsafe { Fast::of(call) })
    }

    #[inline]
    pub fn native(&self) -> Option<Native> {
        match self.fast()? {
            Fast::Native(n) => Some(*n),
            _ => None,
        }
    }

    /// As [`Self::native`], where it is.
    #[inline]
    pub fn fast_native(&self) -> Option<&Native> {
        match self.fast()? {
            Fast::Native(n) => Some(n),
            _ => None,
        }
    }

    /// The function that this one calls and the `this` it gives that, if it is a bound one that adds no arguments.
    #[inline]
    pub fn bound_to(&self) -> Option<(Value<'scope>, Value<'scope>)> {
        match self.fast()? {
            Fast::Bound(b) => Some((b.target, b.this)),
            _ => None,
        }
    }

    /// The function of a native closure, and whether it is a [`NativeClosure::constant`] one.
    #[inline]
    pub fn native_closure(&self) -> Option<(ClosureFn, bool)> {
        match self.fast() {
            Some(Fast::Host(h)) => return Some((h.f, h.constant)),
            Some(_) => return None,
            None => {}
        }
        match &self.borrow().kind {
            ObjectKind::NativeClosure(c) => Some((c.f, c.constant)),
            _ => None,
        }
    }

    /// How this getter of the embedder gives something without a call, if it does.
    #[inline]
    pub fn quiet(&self) -> Option<crate::QuietFn> {
        match self.fast()? {
            Fast::Host(h) => h.quiet,
            _ => None,
        }
    }

    /// The function of a native closure of the embedder and its first two slots.
    #[inline]
    pub fn host_closure(&self) -> Option<(ClosureFn, [Value<'scope>; 2])> {
        match self.fast()? {
            Fast::Host(h) => Some((h.f, h.first)),
            _ => None,
        }
    }

    #[inline]
    pub fn regexp(&self) -> Option<RegExpData<'scope>> {
        match self.fast()? {
            Fast::RegExp(r) => Some(*r),
            _ => None,
        }
    }

    #[inline]
    pub fn has_symbols(&self) -> bool {
        self.class() & Class::SYMBOLS != 0
    }

    #[inline]
    pub fn closure(&self) -> Option<Closure<'scope>> {
        match self.fast()? {
            Fast::Closure(c) => Some(*c),
            _ => None,
        }
    }

    /// Where [`Self::closure`] is, until the next collection.
    pub fn closure_place(&self) -> Option<*const Closure<'scope>> {
        match self.fast()? {
            Fast::Closure(c) => Some(core::ptr::from_ref(c)),
            _ => None,
        }
    }

    pub fn set_proto(&self, mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>) {
        self.write_proto(mc, proto);
        self.props.part(mc, &self.root(mc));
        self.bump_if_watched();
        self.note_change();
    }

    #[inline]
    pub fn props(&self) -> &crate::Props<'scope> {
        &self.props
    }

    /// Whether there is nothing to the object that its memory, and that of a function it is, does not say.
    pub(crate) fn is_bare(&self) -> bool {
        !self.data.has_value() && matches!(self.fast(), None | Some(Fast::Closure(_)))
    }

    /// Where it says what the object does when it is called.
    pub(crate) fn call_data(&self) -> Option<ScopeLocal<'scope, crate::Erased>> {
        self.call.get()
    }

    #[inline]
    pub fn elements(&self) -> &crate::ValueArray<'scope> {
        &self.elements
    }

    pub(crate) const FLAG_DIGIT: u8 = 1;
    pub(crate) const FLAG_WATCHED: u8 = 2;
    pub(crate) const FLAG_NON_EXTENSIBLE: u8 = 4;
    pub(crate) const FLAG_LENGTH_READONLY: u8 = 8;
    /// Set for good when the object is made, see [`Object::hosting`].
    const FLAG_HOSTING: u8 = 16;
    /// See [`Object::watch_global`].
    pub(crate) const FLAG_GLOBAL: u8 = 32;
    /// An array with gaps between its elements, which are plain. It has [`Self::FLAG_DIGIT`] and a sparse length too, but none of the names of its
    /// properties is an index.
    pub(crate) const FLAG_GAPS: u8 = 64;
    /// An array of which no element can be changed. It gets no more either, and its length is read-only. All that writes elements asks for this, or for one
    /// of the other two.
    pub(crate) const FLAG_FROZEN: u8 = 128;
    pub(crate) const SPARSE_OFFSET: usize = core::mem::offset_of!(Object<'static>, sparse_length);
    pub(crate) const ELEMENTS_OFFSET: usize = core::mem::offset_of!(Object<'static>, elements);

    #[inline]
    pub(crate) fn flags(&self) -> u8 {
        self.flags.get()
    }

    const fn first_flags(non_extensible: bool, length_readonly: bool) -> u8 {
        (if non_extensible { Self::FLAG_NON_EXTENSIBLE } else { 0 }) | if length_readonly { Self::FLAG_LENGTH_READONLY } else { 0 }
    }

    fn set_flag(&self, flag: u8, on: bool) {
        self.flags.set(if on { self.flags() | flag } else { self.flags() & !flag });
    }

    /// What [`Mutation::set_owner`] said when the object was made.
    #[inline]
    pub fn owner(&self) -> u16 {
        self.owner.get()
    }

    /// For an object that is made later than it would seem.
    pub(crate) fn set_owner(&self, owner: u16) {
        self.owner.set(owner);
    }

    /// This object and `other` change owners, for an embedder that makes one stand for the other.
    pub fn swap_owner(&self, other: &Self) {
        let ours = self.owner();
        self.owner.set(other.owner());
        other.owner.set(ours);
    }

    #[inline]
    pub fn non_extensible(&self) -> bool {
        self.flags() & Self::FLAG_NON_EXTENSIBLE != 0
    }

    pub fn set_non_extensible(&self, _: &Mutation<'scope>, on: bool) {
        self.set_flag(Self::FLAG_NON_EXTENSIBLE, on);
    }

    #[inline]
    pub fn length_readonly(&self) -> bool {
        self.flags() & Self::FLAG_LENGTH_READONLY != 0
    }

    pub fn set_length_readonly(&self, _: &Mutation<'scope>, on: bool) {
        self.set_flag(Self::FLAG_LENGTH_READONLY, on);
    }

    #[inline]
    pub(crate) fn is_frozen_list(&self) -> bool {
        self.flags() & Self::FLAG_FROZEN != 0
    }

    /// Whether what [`Self::close`] and [`Self::is_closed`] look at is all there is to the object.
    fn is_simple(&self) -> bool {
        // An array is plain too.
        let whole = if self.is_array() { self.sparse_length() == 0 && !self.digit_keys() } else { self.is_plain() };
        whole && !self.has_symbols()
    }

    /// Seals or freezes an object that is not extensible, if that is quickly done: else nothing is changed.
    pub(crate) fn close(&self, mc: &Mutation<'scope>, frozen: bool) -> bool {
        let list = self.is_array() && !self.elements.is_empty();
        // Only an array of which all elements are frozen has them where others do.
        if !self.is_simple() || self.is_wide() || list && !frozen || !self.props.close(mc, frozen) {
            return false;
        }
        if self.is_array() && frozen {
            self.set_flag(Self::FLAG_FROZEN | Self::FLAG_LENGTH_READONLY, true);
        }
        self.note_change();
        true
    }

    /// Whether all properties with texts for names, but the `length` of an array, are known to be configurable without a look at each of them.
    #[inline]
    pub(crate) fn is_open(&self) -> bool {
        (self.has_ordinary_properties() || self.is_array() && !self.is_frozen_list()) && self.props.is_open()
    }

    /// Whether an object that is not extensible is sealed or frozen, if that is quickly told.
    pub(crate) fn is_closed(&self, frozen: bool) -> Option<bool> {
        if !self.is_simple() {
            return None;
        }
        let list = self.is_frozen_list() || !self.is_array() || self.elements.is_empty() && !(frozen && !self.length_readonly());
        Some(list && self.props.is_closed(frozen))
    }

    pub(crate) fn digit_keys(&self) -> bool {
        self.flags() & Self::FLAG_DIGIT != 0
    }

    pub fn watched(&self) -> bool {
        self.flags() & Self::FLAG_WATCHED != 0
    }

    /// From now on it is noted when this object, which others inherit from, gets elements, other properties or another prototype.
    pub fn watch(&self) {
        self.flags.set(self.flags() | Self::FLAG_WATCHED);
    }

    /// The object has another shape or prototype now, or its properties are not where those of an ordinary one are.
    #[inline]
    fn note_change(&self) {
        if self.flags() & (Self::FLAG_WATCHED | Self::FLAG_GLOBAL) != 0 {
            self.noted();
        }
    }

    #[cold]
    fn noted(&self) {
        if self.watched() {
            super::changed();
        }
        if self.flags() & Self::FLAG_GLOBAL != 0 {
            super::globals_changed();
        }
    }

    /// As [`Self::watch`] for an object that has global variables, which gets new ones all the time: see [`crate::globals`].
    pub fn watch_global(&self) {
        self.flags.set(self.flags() | Self::FLAG_GLOBAL);
    }

    fn note_digit(&self) {
        if self.flags() & Self::FLAG_DIGIT == 0 {
            self.flags.set(self.flags() | Self::FLAG_DIGIT);
            self.bump_if_watched();
        }
    }

    fn bump_if_watched(&self) {
        if self.watched() {
            crate::bump_indexed();
        }
    }

    pub(crate) fn anchors_plain_arrays(&self, root: JsObject<'scope>) -> bool {
        let quiet = |o: &Object<'scope>| o.sparse_length() == 0 && !o.digit_keys();
        self.is_array() && quiet(self) && self.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, root)) && root.has_ordinary_properties() && quiet(&root) && root.proto().is_none()
    }

    fn class(&self) -> u8 {
        self.class.get()
    }

    /// Element `i` of an array that has it, if it takes no search to find it.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn element_near(&self, i: f64) -> Option<Value<'scope>> {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the comparison confirms it is an index")]
        let at = i as u32;
        if self.is_array() && f64::from(at) == i { self.elements.get_near(at as usize) } else { None }
    }

    #[inline]
    pub fn is_array(&self) -> bool {
        self.class() & Class::ARRAY != 0
    }

    #[inline]
    pub fn has_ordinary_properties(&self) -> bool {
        self.class() & Class::ORDINARY != 0
    }

    #[inline]
    pub fn is_plain(&self) -> bool {
        self.class() & Class::PLAIN != 0
    }

    /// See [`Exotic::front`](crate::Exotic::front).
    #[inline]
    pub fn front(o: JsObject<'scope>) -> Option<(JsObject<'scope>, Option<JsObject<'scope>>)> {
        o.get().exotic()?.front(o)
    }

    /// How the embedder answers for this object, if it is one of its exotic objects.
    #[inline]
    pub(crate) fn exotic(&self) -> Option<&'static dyn crate::Exotic> {
        if self.is_plain() {
            return None;
        }
        match self.borrow().kind {
            ObjectKind::Exotic { by, .. } => Some(by),
            _ => None,
        }
    }

    #[inline]
    pub fn is_callable(&self) -> bool {
        self.class() & Class::CALLABLE != 0
    }

    /// How long an array is said to be that has not all of its elements in one piece from its start, or none of some; 0 for one that is as long as it has
    /// elements.
    #[inline]
    pub fn sparse_length(&self) -> u32 {
        let n = self.sparse_length.get();
        if n == 0 { 0 } else { self.settled_sparse_length(n) }
    }

    /// An array that was made with a length has got all of its elements at some time, and is like any other from then on.
    fn settled_sparse_length(&self, n: u32) -> u32 {
        if self.elements.len() < n as usize || !self.is_array() || self.has_gaps() || self.digit_keys() || self.watched() {
            return n;
        }
        self.sparse_length.set(0);
        0
    }

    fn raise_sparse_length(&self, n: u32) {
        let old = self.sparse_length.get();
        if n > old {
            self.sparse_length.set(n);
            if old == 0 {
                self.bump_if_watched();
            }
        }
    }

    /// As [`Self::array_length`], if that takes no call.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn length_near(&self) -> Option<u32> {
        if self.is_array() && self.sparse_length.get() == 0 { u32::try_from(self.elements.len()).ok() } else { None }
    }

    pub fn array_length(&self) -> Option<u32> {
        self.is_array().then(|| u32::try_from(self.elements.len()).unwrap_or(u32::MAX).max(self.sparse_length()))
    }

    #[inline]
    pub(crate) fn has_gaps(&self) -> bool {
        self.flags() & Self::FLAG_GAPS != 0
    }

    /// The element `i`, if there is one and it is between gaps.
    #[inline]
    pub fn between_gaps(&self, i: u32) -> Option<Value<'scope>> {
        if self.has_gaps() { self.elements.between_gaps(i as usize).map(crate::ValueCell::get) } else { None }
    }

    /// The element `i`, if this is an array that has it.
    #[inline]
    pub fn element(&self, i: Value<'scope>) -> Option<Value<'scope>> {
        let i = i.as_number().filter(|_| self.is_array()).and_then(crate::index_of_number)?;
        self.elements.get(i as usize).or_else(|| self.between_gaps(i))
    }

    /// The indices of the elements between gaps.
    pub fn indices_between_gaps(&self) -> Vec<u32> {
        if self.has_gaps() { self.elements.all_between_gaps().into_iter().map(|(i, _)| i).collect() } else { Vec::new() }
    }

    /// How much there is to look at for [`Self::far_indices`].
    pub fn far_count(&self) -> usize {
        self.props.len() + if self.has_gaps() { self.elements.among_gaps() } else { 0 }
    }

    /// The indices, in order, of the elements that come after those in one piece from the start. None if this is no array, if it inherits elements, or if
    /// reading one could run code.
    pub fn far_indices(&self) -> Option<Vec<u32>> {
        if !self.is_array() || !self.no_indexed_protos() {
            return None;
        }
        if !self.digit_keys() {
            return Some(Vec::new());
        }
        let near = self.elements.len();
        let mut far = self.indices_between_gaps();
        let mut plain = true;
        self.props.each_key(|name, _| {
            if !plain || !name.starts_with(|c: char| c.is_ascii_digit()) {
                return;
            }
            let data = self.props.position(name).is_some_and(|i| matches!(self.props.slot(i), Slot::Data(_)));
            match crate::index_of_str(name) {
                Some(i) if data => far.push(i),
                // Larger than any index, and still what a method can come to
                _ => plain = false,
            }
        });
        far.retain(|&i| i as usize >= near);
        far.sort_unstable();
        plain.then_some(far)
    }

    /// Lets this array have gaps, if it can. Those that others inherit from had better not.
    fn open_gaps(&self, mc: &Mutation<'scope>) -> bool {
        if self.has_gaps() {
            return true;
        }
        if !self.is_array() || self.digit_keys() || self.watched() {
            return false;
        }
        let n = self.array_length().unwrap_or(0);
        self.elements.open_gaps(mc);
        self.flags.set(self.flags() | Self::FLAG_DIGIT | Self::FLAG_GAPS);
        self.sparse_length.set(n);
        true
    }

    /// Puts an element where there is none, if this array has gaps or gets them, and few enough for that to be worth it.
    fn fill_gap(&self, mc: &Mutation<'scope>, i: u32, value: Value<'scope>) -> bool {
        /// Up to so many elements an array may be said to have before it has them.
        const SAID: u32 = 1 << 25;
        const GAP: u32 = 1024;
        let n = self.array_length().unwrap_or(0);
        let worth = if i < n { n <= SAID } else { i - n < GAP };
        if worth && self.open_gaps(mc) && self.elements.fill_gap(mc, i as usize, value) {
            self.sparse_length.set(n.max(i + 1));
            self.close_gaps(mc);
            return true;
        }
        self.leave_gaps(mc);
        false
    }

    /// If all are filled this is an array like others again.
    fn close_gaps(&self, mc: &Mutation<'scope>) {
        let n = self.sparse_length();
        if self.elements.among_gaps() == n as usize {
            self.elements.close_gaps(mc, n as usize);
            self.sparse_length.set(0);
            self.flags.set(self.flags() & !(Self::FLAG_DIGIT | Self::FLAG_GAPS));
            self.bump_if_watched();
        }
    }

    /// The elements between gaps become properties like others.
    #[cold]
    fn leave_gaps(&self, mc: &Mutation<'scope>) {
        if !self.has_gaps() {
            return;
        }
        // Those at the start stay elements.
        let mut all = self.elements.all_between_gaps();
        let first = all.iter().zip(0..).take_while(|((i, _), k)| i == k).count();
        self.elements.truncate_gaps(mc, first);
        self.elements.close_gaps(mc, first);
        self.set_flag(Self::FLAG_GAPS, false);
        for (i, v) in all.drain(first..) {
            self.push_prop(mc, &alloc::format!("{i}"), Property::data(v));
        }
    }

    pub(crate) fn write_index(&self, mc: &Mutation<'scope>, i: u32, value: Value<'scope>) -> bool {
        if !self.is_array() {
            return false;
        }
        let (at, n) = (i as usize, self.elements.len());
        if self.is_frozen_list() {
            return false;
        }
        if at < n {
            self.elements.set(mc, at, value);
            return true;
        }
        if at == n && self.can_append(i) {
            self.elements.push(mc, value);
            return true;
        }
        if self.has_gaps() {
            if let Some(cell) = self.elements.between_gaps(at) {
                cell.set(mc, value);
                return true;
            }
        } else if at == n || self.digit_keys() {
            return false;
        }
        let may = !self.non_extensible() && (!self.length_readonly() || i < self.array_length().unwrap_or(0)) && i != u32::MAX;
        may && self.no_indexed_protos() && self.fill_gap(mc, i, value)
    }

    /// Does `list[i] = value` for a list that has this element or gets it as its last one; false, and nothing done, if it takes more.
    #[inline]
    pub fn put_element(&self, mc: &Mutation<'scope>, i: Value<'scope>, value: Value<'scope>) -> bool {
        self.is_array() && i.as_number().and_then(crate::index_of_number).is_some_and(|i| self.write_index(mc, i, value))
    }

    /// As [`Self::put_element`] for the most common way that a list gets one more element: it is one of `context`'s arrays, whose prototypes are as they were
    /// made as far as elements go.
    #[inline]
    pub fn put_next_element(&self, mc: &Mutation<'scope>, context: &crate::Context<'scope>, i: Value<'scope>, value: Value<'scope>) -> bool {
        const NOT: u8 = Object::FLAG_NON_EXTENSIBLE | Object::FLAG_LENGTH_READONLY | Object::FLAG_DIGIT;
        #[expect(clippy::cast_precision_loss, reason = "arrays are far shorter than 2^53")]
        let next = self.is_array() && i.as_number() == Some(self.elements.len() as f64) && self.elements.len() < u32::MAX as usize;
        let plain = next && self.flags() & NOT == 0 && self.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, context.array_proto));
        if !plain || !context.indexed_fast() || !context.array_proto.elements().is_empty() {
            return false;
        }
        self.elements.push(mc, value);
        true
    }

    /// Whether this is an array for which there is nothing at `i`, neither in it nor in what it inherits from.
    #[inline]
    pub fn lacks_element(&self, i: Value<'scope>) -> bool {
        self.is_array()
            && i.as_number().and_then(crate::index_of_number).is_some_and(|i| {
                i as usize >= self.elements.len() && if self.has_gaps() { self.between_gaps(i).is_none() } else { !self.digit_keys() }
            })
            && self.no_indexed_protos()
    }

    /// Gives the array that a literal makes its element `i`, unless that takes more than to put it there.
    #[inline]
    pub fn put_new_element(&self, mc: &Mutation<'scope>, i: f64, value: Value<'scope>) -> bool {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the comparison confirms it is an index")]
        let at = i as usize;
        let n = self.elements.len();
        if !self.is_array() || self.sparse_length() != 0 || at as f64 != i || at > n || self.is_frozen_list() {
            return false;
        }
        if at == n {
            self.elements.push(mc, value);
        } else {
            self.elements.set(mc, at, value);
        }
        true
    }

    /// Moves `count` elements of an array from `from` on to `to`, which can be past its end, and tells whether it could.
    pub fn move_elements(&self, mc: &Mutation<'scope>, from: u32, to: u32, count: u32) -> bool {
        let n = self.elements.len();
        let (from, to, count) = (from as usize, to as usize, count as usize);
        if !self.is_array() || self.is_frozen_list() || from + count > n || to > n || u32::try_from(to + count).is_err() {
            return false;
        }
        if to + count > n {
            if !self.can_append(u32::try_from(n).unwrap_or(u32::MAX)) {
                return false;
            }
            (n..to + count).for_each(|_| self.elements.push(mc, Value::Undefined));
        }
        self.elements.move_within(mc, from, to, count);
        true
    }

    pub fn fill_index(&self, mc: &Mutation<'scope>, from: u32, to: u32, value: Value<'scope>) -> bool {
        let n = self.elements.len();
        if !self.is_array() || self.is_frozen_list() || from as usize > n || to == u32::MAX {
            return false;
        }
        if to as usize > n && !self.can_append(u32::try_from(n).unwrap_or(u32::MAX)) {
            return false;
        }
        self.elements.fill(mc, from as usize, to as usize, value);
        true
    }

    fn can_append(&self, i: u32) -> bool {
        !self.non_extensible() && !self.length_readonly() && (self.sparse_length() <= i || !self.digit_keys()) && self.no_indexed_protos()
    }

    pub fn no_indexed_protos(&self) -> bool {
        let mut cur = self.proto();
        while let Some(p) = cur {
            let indexed = if p.is_array() {
                !p.elements.is_empty()
            } else if p.has_ordinary_properties() {
                false
            } else {
                !matches!(p.borrow().kind, ObjectKind::Arguments(_))
            };
            if indexed || p.sparse_length() > 0 || p.digit_keys() {
                return false;
            }
            cur = p.proto();
        }
        true
    }

    pub fn spill(&self, mc: &Mutation<'scope>, from: usize) {
        let n = self.elements.len();
        if !self.is_array() || from >= n {
            return;
        }
        debug_assert!(!self.is_frozen_list(), "nothing that would need this can be done to one");
        let moved: Vec<Value<'scope>> = (from..n).map(|i| self.elements.get(i).unwrap_or_default()).collect();
        self.elements.truncate(mc, from);
        for (i, v) in (from..).zip(moved) {
            self.push_prop(mc, &alloc::format!("{i}"), Property::data(v));
        }
        self.raise_sparse_length(u32::try_from(n).unwrap_or(u32::MAX));
    }

    /// Does `list.length = n` for a list whose elements are all in one piece and which gets no longer; false, and nothing done, if it takes more.
    #[inline]
    pub fn shorten(&self, mc: &Mutation<'scope>, n: Value<'scope>) -> bool {
        let Some(n) = n.as_number() else { return false };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the comparison confirms it is a length")]
        let len = n as usize;
        if !self.is_array() || len as f64 != n || len > self.elements.len() || self.sparse_length() != 0 || self.digit_keys() || self.length_readonly() {
            return false;
        }
        self.elements.truncate(mc, len);
        true
    }

    pub fn set_array_length(&self, mc: &Mutation<'scope>, n: u32) {
        if !self.is_array() {
            return;
        }
        let len = n as usize;
        if self.has_gaps() {
            self.elements.truncate_gaps(mc, len);
            self.sparse_length.set(n);
            return self.close_gaps(mc);
        }
        self.elements.truncate(mc, len);
        let dense = self.elements.len();
        if self.sparse_length() > 0 {
            self.props.retain(mc, |k| crate::index_of_str(k).is_none_or(|i| i < n));
            self.note_change();
        }
        let prev = self.sparse_length();
        let next = if len > dense { n } else { 0 };
        self.sparse_length.set(next);
        if (prev == 0) != (next == 0) {
            self.bump_if_watched();
        }
    }

    pub(crate) fn own_str(&self, mc: &Mutation<'scope>, k: &str) -> Option<Property<'scope>> {
        if self.is_array()
            && let Some(i) = crate::index_of_str(k)
            && let Some(v) = self.elements.get(i as usize).or_else(|| self.between_gaps(i))
        {
            let open = !self.is_frozen_list();
            return Some(Property { writable: open, configurable: open, ..Property::data(v) });
        }
        self.get_own(mc, k)
    }

    pub(crate) fn own_slot(&self, mc: &Mutation<'scope>, key: Key<'_, 'scope>) -> Option<Property<'scope>> {
        match key {
            Key::Str(k) => self.own_str(mc, k),
            Key::Sym(_) if !self.has_symbols() => None,
            Key::Sym(s) => self.borrow().get_own_symbol(s),
        }
    }

    fn put_str(&self, mc: &Mutation<'scope>, k: &str, value: Value<'scope>) -> Option<bool> {
        match self.props.position(k) {
            Some(i) => match (self.props.attrs(i).writable(), self.props.slot(i)) {
                (true, Slot::Data(_)) => {
                    self.props.set_slot(mc, i, Slot::Data(value));
                    Some(true)
                }
                (false, Slot::Data(_)) => Some(false),
                _ => None,
            },
            None if self.non_extensible() => Some(false),
            None => {
                self.store_str(mc, k, Property::data(value));
                Some(true)
            }
        }
    }

    pub(crate) fn store_str(&self, mc: &Mutation<'scope>, k: &str, prop: Property<'scope>) {
        let plain = prop.enumerable && prop.writable && prop.configurable;
        let index = if self.is_array() { crate::index_of_str(k) } else { None };
        if let Some(i) = index {
            let at = i as usize;
            if self.is_frozen_list() && at < self.elements.len() {
                // Only what it is already gets past the checks.
                return;
            }
            if self.has_gaps() {
                match (prop.slot, plain, self.elements.between_gaps(at)) {
                    (Slot::Data(v), true, Some(cell)) => return cell.set(mc, v),
                    (Slot::Data(v), true, None) if self.fill_gap(mc, i, v) => return,
                    _ => self.leave_gaps(mc),
                }
            }
            let n = self.elements.len();
            let stored = self.get_own(mc, k).is_some();
            match (prop.slot, plain) {
                (Slot::Data(v), true) if at < n => return self.elements.set(mc, at, v),
                (Slot::Data(v), true) if at == n && !stored => return self.elements.push(mc, v),
                (Slot::Data(v), true) if at > n && !self.digit_keys() && self.fill_gap(mc, i, v) => return,
                _ if at < n => self.spill(mc, at),
                _ => {}
            }
        }
        self.define(mc, k, prop);
        if let Some(i) = index {
            self.raise_sparse_length(i.saturating_add(1));
        }
    }

    pub(crate) fn unstore_str(&self, mc: &Mutation<'scope>, k: &str) {
        if self.is_array()
            && let Some(i) = crate::index_of_str(k)
            && ((i as usize) < self.elements.len() || self.has_gaps())
        {
            let (at, n) = (i as usize, self.elements.len());
            if at + 1 == n {
                self.elements.truncate(mc, at);
                return self.raise_sparse_length(u32::try_from(n).unwrap_or(u32::MAX));
            }
            if self.open_gaps(mc) {
                return self.elements.make_gap(mc, at);
            }
            self.spill(mc, at);
        }
        if let Some(i) = self.position(k) {
            self.props.remove(mc, i, self.is_wide());
            self.note_change();
        }
    }

    #[inline]
    fn resolved(&self, mc: &Mutation<'scope>, i: usize, mut p: Property<'scope>) -> Property<'scope> {
        if let Slot::Data(v) = p.slot
            && let Some(l) = v.as_lazy()
        {
            // SAFETY: objects are only ever in the heap.
            let v = l.resolve(unsafe { ScopeLocal::from_raw(self) }, mc);
            self.props.set_slot(mc, i, Slot::Data(v));
            p.slot = Slot::Data(v);
        }
        p
    }

    pub fn set_at(&self, mc: &Mutation<'scope>, at: usize, value: Value<'scope>) {
        if at < self.props.places() {
            self.props.set_slot(mc, at, Slot::Data(value));
        }
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        self.props.position(key)
    }

    /// The object gets the private field `key` (see [`crate::SymbolData::private`]), which it does not have.
    pub(crate) fn push_private(&self, mc: &Mutation<'scope>, key: &str, value: Value<'scope>) {
        self.props.push_as(mc, key, Slot::Data(value), crate::Attrs::PRIVATE, self.is_wide(), || self.root(mc));
        self.note_change();
    }

    fn push_prop(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        if key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            self.note_digit();
        }
        self.props.push(mc, key, prop, self.is_wide(), || self.root(mc));
        self.note_change();
    }

    fn is_wide(&self) -> bool {
        self.class() & Class::WIDE != 0
    }

    /// The object keeps a shape however many properties it gets (up to `MAX_WIDE` when one is removed or redefined).
    pub fn widen(&self) {
        self.class.set(self.class.get() | Class::WIDE);
    }

    /// This object is to be the prototype of many: it and what it inherits from have shapes from now on, also if they
    /// have so many properties that they became dictionaries. Caches only know shapes.
    pub fn settle(&self, mc: &Mutation<'scope>) {
        let mut next = Some(self);
        while let Some(o) = next.filter(|o| !o.is_wide()) {
            o.widen();
            o.props.settle(mc, 0);
            o.note_change();
            next = o.proto().map(|p| p.get());
        }
    }

    /// This object, a dictionary, gets a shape of its own, as it is read much more often than it loses properties.
    /// That says what the prototype is, as those of others do, for machine code to find the properties by.
    pub fn settle_alone(&self, mc: &Mutation<'scope>) {
        let root = match self.root(mc) {
            crate::Root::Of(root) => root.id(),
            crate::Root::Nobody => crate::Shape::NOBODY,
            crate::Root::Alone => 0,
        };
        self.props.settle(mc, root);
        self.note_change();
    }

    /// Where its first property starts from.
    fn root(&self, mc: &Mutation<'scope>) -> crate::Root<'scope> {
        match self.proto().map(|p| p.get().root_shape(mc)) {
            Some(root) if self.is_plain() => crate::Root::Of(root),
            Some(root) => crate::Root::Of(root.get().get().unplain(mc)),
            None if self.is_plain() => crate::Root::Nobody,
            None => crate::Root::Alone,
        }
    }

    /// Gives a new plain object without properties a shape, which says what its prototype is. It is for those whose methods get called: others do without.
    pub fn begin(&self, mc: &Mutation<'scope>) {
        if let (true, Some(proto)) = (self.is_plain(), self.proto()) {
            self.props.begin(proto.get().root_shape(mc));
        }
    }

    pub(crate) fn root_shape(&self, mc: &Mutation<'scope>) -> crate::ShapeRef<'scope> {
        // Few objects are prototypes, so this is not in each of them.
        // SAFETY: it is in the heap, and a slot of its own, whoever borrows the rest.
        let slot = unsafe { &(*self.data.place_or(mc, || self.unit_state())).root };
        match slot.get() {
            Some(h) => h,
            None => {
                // SAFETY: objects are only ever in the heap.
                let h = crate::Shape::root_of(mc, unsafe { ScopeLocal::from_raw(self) });
                slot.set(Some(h));
                h
            }
        }
    }

    /// What machine code relies on: a shape says what the prototype is, and that the object is a plain one.
    pub fn fits_shape(&self) -> bool {
        self.props.shape_ref().is_none_or(|shape| !shape.is_of_plain() || self.is_plain() && self.root_id() == Some(shape.root()))
    }

    /// The [`crate::Shape::root`] of what a plain object with this one's prototype starts from, if there was one.
    fn root_id(&self) -> Option<usize> {
        match self.proto() {
            // SAFETY: as in `root_shape`.
            Some(p) => p.get().data.place().and_then(|state| unsafe { &(*state).root }.get()).map(paragc::Handle::id),
            None => Some(crate::Shape::NOBODY),
        }
    }

    /// Whether [`Self::push_to`] may give the object the shape `to`, which another of its shape got: if that is none, the other may have had
    /// another prototype.
    #[inline]
    pub fn leads_to(&self, to: crate::ShapeRef<'scope>) -> bool {
        if self.props.shape_id().is_some() {
            return true;
        }
        self.is_plain() && !self.props.is_dict() && self.root_id() == Some(to.get().get().root())
    }

    /// Where the properties are that are not in the object itself, with room for number `i` of them, if they can be in one piece. Nothing that a script can
    /// see changes. Only for an object that nobody watches: others know where its properties are.
    pub fn make_room(&self, mc: &Mutation<'scope>, i: usize) -> Option<*const u8> {
        if self.flags() & (Self::FLAG_WATCHED | Self::FLAG_GLOBAL) != 0 {
            return None;
        }
        self.props.make_room(mc, i)
    }

    pub fn push_to(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slot: Slot<'scope>) {
        debug_assert!(self.leads_to(to));
        if to.digit_keys() {
            self.note_digit();
        }
        self.props.push_to(mc, to, slot);
        self.note_change();
    }

    /// As [`Self::push_to`] with a value for property `i`, for an object that has properties already, if that takes no call: if there is room, and nobody
    /// has to know. False, and nothing done, if not.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn push_near(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, i: usize, v: Value<'scope>) -> bool {
        if self.flags() & (Self::FLAG_WATCHED | Self::FLAG_GLOBAL | Self::FLAG_NON_EXTENSIBLE) != 0 || self.props.shape_id().is_none() {
            // Without a shape the other object may have had another prototype: see `Self::leads_to`.
            return false;
        }
        debug_assert!(self.is_plain() && self.leads_to(to));
        debug_assert!(!to.digit_keys() || self.digit_keys(), "a name that begins with a digit is not for this");
        self.props.push_near(mc, to, i, v)
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        if to.digit_keys() {
            self.note_digit();
        }
        self.props.fill(mc, to, slots);
        self.note_change();
    }

    pub fn share_regexp(mc: &Mutation<'scope>, data: RegExpData<'scope>) -> RegExpShared<'scope> {
        RegExpShared(mc.alloc(FastCell { kind: FastKind::RegExp, data }))
    }

    pub fn regexp_with(mc: &Mutation<'scope>, proto: JsObject<'scope>, shared: RegExpShared<'scope>) -> JsObject<'scope> {
        let data = ScopeLocal::get(shared.0).data;
        let state = ObjectState { kind: ObjectKind::RegExp(data), ..ObjectState::default() };
        let class = Class::of(&state.kind) | Class::unit(&state).unwrap_or(0);
        mc.alloc_shareable(Object {
            proto: GcSlot::from(Some(proto)),
            call: GcSlot::from(Some(crate::erase(shared.0))),
            props: crate::Props::default(),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(class),
            flags: crate::IsoCell::new(0),
            owner: crate::IsoCell::new(mc.owner()),
            sparse_length: crate::IsoCell::new(0),
            data: GcCell::empty(),
        })
    }

    pub fn get_own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Property<'scope>> {
        self.props.lookup(key).map(|(i, p)| self.resolved(mc, i, p))
    }

    /// As [`Self::get_own`], for a name that is looked for in several objects.
    pub(crate) fn get_own_name(&self, mc: &Mutation<'scope>, name: &crate::storage::shape::Name<'_>) -> Option<Property<'scope>> {
        self.props.lookup_name(name).map(|(i, p)| self.resolved(mc, i, p))
    }

    pub fn own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Value<'scope>> {
        self.get_own(mc, key).and_then(|p| p.value())
    }

    pub fn set(&self, mc: &Mutation<'scope>, key: &str, value: Value<'scope>) {
        match self.position(key) {
            Some(i) => {
                if self.props.attrs(i).writable() {
                    self.props.set_slot(mc, i, Slot::Data(value));
                }
            }
            None => self.push_prop(mc, key, Property::data(value)),
        }
    }

    pub fn define(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        match self.position(key) {
            Some(i) => {
                self.props.replace(mc, i, prop, self.is_wide());
                self.note_change();
            }
            None => self.push_prop(mc, key, prop),
        }
    }

    /// Gives this object, which has no properties of its own yet, those of `other`, which has only a few. False, and nothing has happened, if one of the
    /// two is out of the ordinary.
    pub fn start_with(&self, mc: &Mutation<'scope>, other: &Self) -> bool {
        let is_simple = |o: &Self| o.has_ordinary_properties() && !o.has_symbols() && !o.props.is_dict();
        if !is_simple(self) || !is_simple(other) || self.props.len() > 0 || self.non_extensible() {
            return false;
        }
        for i in 0..other.props.len() {
            let key = other.props.key(i);
            if let Some(prop) = other.get_own(mc, &key) {
                self.push_prop(mc, &key, prop);
            }
        }
        true
    }

    pub fn remove(&self, mc: &Mutation<'scope>, key: &str) -> bool {
        match self.position(key) {
            Some(i) if self.props.attrs(i).configurable() => {
                self.props.remove(mc, i, self.is_wide());
                self.note_change();
                true
            }
            Some(_) => false,
            None => true,
        }
    }
}

impl<'scope> From<ObjectKind<'scope>> for ObjectData<'scope> {
    fn from(kind: ObjectKind<'scope>) -> Self {
        Self { kind, ..Self::default() }
    }
}
