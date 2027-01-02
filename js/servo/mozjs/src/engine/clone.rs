/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Structured clones: values written to bytes and read back, in another realm or another process.
//!
//! The format is our own, little-endian: magic, version, how many objects were transferred and
//! whether they were read, where their list starts, then the value, then that list. A value is a
//! tag and what belongs to it. Objects are numbered in the order they are written, transferred
//! ones first, and are written once: later uses give the number.
//!
//! The collector is held off while a clone is written or read, so objects stay where they are.

use std::collections::HashMap;

use std::sync::Arc;

use super::*;
use crate::sys::jsapi::JSStructuredCloneCallbacks as Callbacks;

const MAGIC: [u8; 4] = *b"J8SC";
const VERSION: u32 = 1;
/// Where the header says that the transferred objects were read.
const READ: usize = 12;
const HEADER: usize = 24;

const BUFFER: u32 = 1;
const CUSTOM: u32 = 2;

/// For lengths: none. (A view that follows its buffer, a buffer that cannot be resized.)
const NONE: u64 = u64::MAX;

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Tag {
    Undefined,
    Null,
    False,
    True,
    Number,
    BigInt,
    String,
    /// An object written before.
    Again,
    /// Ends the properties of an object.
    End,
    Object,
    Array,
    /// Of a primitive, which follows.
    Wrapper,
    Date,
    RegExp,
    Map,
    Set,
    Error,
    ArrayBuffer,
    TypedArray,
    DataView,
    /// The embedder's: what its hook wrote follows.
    Host,
    /// Something of [`Shared`], whose number follows.
    Shared,
}

impl Tag {
    fn from_u8(b: u8) -> Option<Self> {
        (b <= Tag::Shared as u8).then(|| unsafe { std::mem::transmute::<u8, Tag>(b) })
    }
}

/// What a clone shares with what was cloned. Bytes cannot say this, so it only gets from one thread to another beside them, and never to another process.
#[derive(Clone)]
enum Shared {
    Buffer(f::SharedBuffer),
    Wasm(j8::executor::WasmShared),
}

/// What a clone shares with what was cloned, for who passes on its bytes: see [`crate::rust::shared_objects`].
#[derive(Clone, Default)]
pub struct SharedObjects(Arc<[Shared]>);

impl SharedObjects {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A clone, as the embedder's buffer keeps it.
#[derive(Default)]
struct Contents {
    bytes: Vec<u8>,
    shared: SharedObjects,
}

/// Whether modules, and whether memory, may be shared.
fn may_share(policy: *const root::JS::CloneDataPolicy) -> (bool, bool) {
    let Some(policy) = (unsafe { policy.as_ref() }) else { return (false, false) };
    let same_agents = policy.allowIntraClusterClonableSharedObjects_;
    (same_agents, same_agents && policy.allowSharedMemoryObjects_)
}

/// The clone failed; what the page is to see of it was already reported.
struct Failed;

type Outcome<T = ()> = Result<T, Failed>;

/// The embedder's hooks and what it wants passed to them.
#[derive(Clone, Copy)]
struct Host {
    callbacks: *const Callbacks,
    closure: Data,
}

impl Host {
    fn callbacks(&self) -> Option<&Callbacks> {
        unsafe { self.callbacks.as_ref() }
    }

    fn report(&self, cx: &Cx, id: u32) -> Failed {
        let message = match id {
            root::JS_SCERR_DUP_TRANSFERABLE => c"duplicate transferable for structured clone",
            root::JS_SCERR_TRANSFERABLE => c"invalid transferable array for structured clone",
            root::JS_SCERR_SHMEM_TRANSFERABLE => {
                c"Shared memory objects must not be in the transfer list"
            }
            root::JS_SCERR_TRANSFERABLE_TWICE => c"structured clone cannot transfer twice",
            root::JS_SCERR_TYPED_ARRAY_DETACHED => c"attempting to access detached ArrayBuffer",
            root::JS_SCERR_NOT_CLONABLE => c"The SharedArrayBuffer object cannot be serialized",
            _ => c"unsupported type for structured data",
        };
        match self.callbacks().and_then(|c| c.reportError) {
            Some(report) => unsafe { report(cx.as_raw(), id, self.closure, message.as_ptr()) },
            None => {
                let _ = cx.scope().throw(f::ErrorKind::Type, &message.to_string_lossy());
            }
        }
        Failed
    }
}

fn ok<T>(cx: &Cx, r: Result<T, f::Error>) -> Outcome<T> {
    cx.checked(r).ok_or(Failed)
}

// Writing.

/// What a `JSStructuredCloneWriter*` points to.
struct Writer<'a> {
    cx: &'a Cx,
    out: Vec<u8>,
    /// Objects written and their numbers.
    seen: HashMap<*mut root::JSObject, u32>,
    /// The same objects in a plain list, for a collection beneath this to find.
    order: Vec<*mut root::JSObject>,
    transferred: Vec<Object>,
    shared: Vec<Shared>,
    policy: *const root::JS::CloneDataPolicy,
    host: Host,
}

impl Writer<'_> {
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    fn tag(&mut self, t: Tag) {
        self.out.push(t as u8);
    }

    fn share(&mut self, shared: Shared) {
        self.tag(Tag::Shared);
        self.u32(self.shared.len() as u32);
        self.shared.push(shared);
    }

    /// Makes room for `n` bytes: a text or buffer may be written any number of times.
    fn room(&mut self, n: usize) -> Outcome {
        const MOST: usize = 2 << 30;
        if self.out.len().saturating_add(n) > MOST || self.out.try_reserve(n).is_err() {
            return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE));
        }
        Ok(())
    }

    fn bytes(&mut self, b: &[u8]) -> Outcome {
        self.room(b.len() + 8)?;
        self.u64(b.len() as u64);
        self.out.extend_from_slice(b);
        Ok(())
    }

    fn string(&mut self, s: Str) -> Outcome {
        self.tag(Tag::String);
        let units = s.get().units();
        let n = units.len();
        let narrow = (0..n).all(|i| units.get(i).is_some_and(|u| u < 0x80));
        self.room(if narrow { n } else { 2 * n } + 8)?;
        self.u64((n as u64) << 1 | u64::from(narrow));
        let units = units.to_vec();
        if narrow {
            self.out.extend(units.iter().map(|u| *u as u8));
        } else {
            self.out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        }
        Ok(())
    }

    /// Reads and numbers the objects to be transferred.
    fn transferables(&mut self, list: Value) -> Outcome {
        if list.is_nullish() {
            return Ok(());
        }
        let invalid = |w: &Self| w.host.report(w.cx, root::JS_SCERR_TRANSFERABLE);
        let Some(array) = list.as_object().filter(|o| o.array_length().is_some()) else {
            return Err(invalid(self));
        };
        for i in 0..array.array_length().unwrap_or(0) {
            let item = ok(self.cx, self.cx.scope().get_index(list, f64::from(i)))?;
            let Some(object) = item.as_object() else { return Err(invalid(self)) };
            let obj = from_object(object);
            let pinned = matches!(&object.get().borrow().kind, f::ObjectKind::ArrayBuffer(b) if b.is_pinned() && b.bytes().is_some());
            if pinned {
                let _ = self.cx.scope().throw(f::ErrorKind::Type, "this ArrayBuffer cannot be transferred");
                return Err(Failed);
            }
            let buffer = match &object.get().borrow().kind {
                // A detached one is refused later, with its own error.
                f::ObjectKind::ArrayBuffer(b) if !b.shared && b.bytes().is_some() && !b.is_detachable() => {
                    return Err(invalid(self));
                }
                f::ObjectKind::ArrayBuffer(b) => Some(b.shared),
                _ => None,
            };
            match buffer {
                Some(true) => {
                    return Err(self.host.report(self.cx, root::JS_SCERR_SHMEM_TRANSFERABLE))
                }
                Some(false) => {}
                None => {
                    let hook = self.host.callbacks().and_then(|c| c.canTransfer);
                    let Some(can) = hook else { return Err(invalid(self)) };
                    let mut same_process = false;
                    let raw = self.cx.as_raw();
                    if !unsafe { can(raw, handle(&obj), &mut same_process, self.host.closure) } {
                        return Err(invalid(self));
                    }
                }
            }
            let number = self.seen.len() as u32;
            self.order.push(obj);
            if self.seen.insert(obj, number).is_some() {
                return Err(self.host.report(self.cx, root::JS_SCERR_DUP_TRANSFERABLE));
            }
            self.transferred.push(object);
        }
        Ok(())
    }

    fn value(&mut self, v: Value) -> Outcome {
        use f::ValueKind as K;
        match v.kind() {
            K::Undefined => self.tag(Tag::Undefined),
            K::Null => self.tag(Tag::Null),
            K::Object(o) => return self.object(o),
            _ if v.as_number().is_some() => {
                self.tag(Tag::Number);
                self.u64(v.as_number().unwrap_or(0.0).to_bits());
            }
            K::Bool(b) => self.tag(if b { Tag::True } else { Tag::False }),
            K::BigInt(b) => {
                self.tag(Tag::BigInt);
                self.bytes(b.get().0.to_string().as_bytes())?;
            }
            K::String(s) => self.string(s)?,
            _ => return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE)),
        }
        Ok(())
    }

    fn object(&mut self, o: Object) -> Outcome {
        /// What to write once the object is no longer borrowed.
        enum Kind {
            Object,
            Array,
            Wrapper(Value),
            Date(f64),
            RegExp(Str, Str),
            Map(Vec<(Value, Value)>),
            Set(Vec<Value>),
            Error,
            Buffer,
            Shared,
            Wasm(j8::executor::WasmShared),
            View(Option<f::ElementKind>, f::ViewData<'static>),
            Host,
        }
        if unsafe { is_opaque(from_object(o)) } {
            return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE));
        }
        let behind = to_object(unsafe { UncheckedUnwrapObject(from_object(o), true) });
        if is_foreign(self.cx, behind) {
            let r = in_realm_of(self.cx, behind, |cx| {
                self.object(behind).map_err(|Failed| cx.failure())
            });
            return ok(self.cx, r);
        }
        if let Some(number) = self.seen.get(&from_object(o)) {
            let number = *number;
            self.tag(Tag::Again);
            self.u32(number);
            return Ok(());
        }
        ok(self.cx, self.cx.scope().check_stack())?;
        self.order.push(from_object(o));
        self.seen.insert(from_object(o), self.seen.len() as u32);
        let kind = match &o.get().borrow().kind {
            f::ObjectKind::Ordinary | f::ObjectKind::Unmade { .. } => Kind::Object,
            f::ObjectKind::Array => Kind::Array,
            f::ObjectKind::Primitive(v) => Kind::Wrapper(*v),
            f::ObjectKind::Date(t) => Kind::Date(*t),
            f::ObjectKind::RegExp(r) => Kind::RegExp(r.source, r.flags),
            f::ObjectKind::Map(m) if !m.weak => {
                Kind::Map(m.entries().iter().flatten().copied().collect())
            }
            f::ObjectKind::Set(s) if !s.weak => {
                Kind::Set(s.entries().iter().flatten().map(|e| e.0).collect())
            }
            f::ObjectKind::Error(_) => Kind::Error,
            f::ObjectKind::ArrayBuffer(b) if b.shared => Kind::Shared,
            f::ObjectKind::ArrayBuffer(_) => Kind::Buffer,
            f::ObjectKind::TypedArray(k, v) => Kind::View(Some(*k), *v),
            f::ObjectKind::DataView(v) => Kind::View(None, *v),
            _ => match j8::executor::WasmShared::of(o.into()) {
                Some(shared) => Kind::Wasm(shared),
                None => Kind::Host,
            },
        };
        match kind {
            Kind::Object => {
                self.tag(Tag::Object);
                self.properties(o)?;
            }
            Kind::Array => {
                self.tag(Tag::Array);
                self.u32(o.array_length().unwrap_or(0));
                self.properties(o)?;
            }
            Kind::Wrapper(v) => {
                if from_value(v).is_symbol() {
                    return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE));
                }
                self.tag(Tag::Wrapper);
                self.value(v)?;
            }
            Kind::Date(t) => {
                self.tag(Tag::Date);
                self.u64(t.to_bits());
            }
            Kind::RegExp(source, flags) => {
                self.tag(Tag::RegExp);
                self.string(source)?;
                self.string(flags)?;
            }
            Kind::Map(entries) => {
                self.tag(Tag::Map);
                self.u32(entries.len() as u32);
                for (k, v) in entries {
                    self.value(k)?;
                    self.value(v)?;
                }
            }
            Kind::Set(entries) => {
                self.tag(Tag::Set);
                self.u32(entries.len() as u32);
                for v in entries {
                    self.value(v)?;
                }
            }
            Kind::Error => self.error(o)?,
            Kind::Shared => {
                let buffer = f::SharedBuffer::of(o.into());
                let Some(buffer) = buffer.filter(|_| may_share(self.policy).1) else {
                    return Err(self.host.report(self.cx, root::JS_SCERR_NOT_CLONABLE));
                };
                self.share(Shared::Buffer(buffer));
            }
            Kind::Wasm(wasm) => {
                let (modules, memory) = may_share(self.policy);
                if !(if wasm.is_memory() { memory } else { modules }) {
                    return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE));
                }
                self.share(Shared::Wasm(wasm));
            }
            Kind::Buffer => {
                self.tag(Tag::ArrayBuffer);
                self.buffer(o)?;
            }
            Kind::View(kind, view) => {
                match kind {
                    Some(kind) => {
                        self.tag(Tag::TypedArray);
                        let all = f::ElementKind::ALL.iter();
                        self.out.push(all.take_while(|k| **k != kind).count() as u8);
                    }
                    None => self.tag(Tag::DataView),
                }
                let detached = unsafe { IsDetachedArrayBufferObject(from_object(view.buffer)) };
                let size = kind.map_or(1, f::ElementKind::size);
                if detached || Scope::view_length(&view, size).is_none() {
                    return Err(self.host.report(self.cx, root::JS_SCERR_TYPED_ARRAY_DETACHED));
                }
                self.u64(view.offset as u64);
                self.u64(view.length.map_or(NONE, |n| n as u64));
                self.object(view.buffer)?;
            }
            Kind::Host => {
                let hook = self.host.callbacks().and_then(|c| c.write);
                let callable = o.is_callable();
                let Some(write) = hook.filter(|_| !callable) else {
                    return Err(self.host.report(self.cx, root::JS_SCERR_UNSUPPORTED_TYPE));
                };
                self.tag(Tag::Host);
                let obj = from_object(o);
                let mut same_process = false;
                let (raw, closure) = (self.cx.as_raw(), self.host.closure);
                let this = ptr::from_mut(self).cast();
                if !unsafe { write(raw, this, handle(&obj), &mut same_process, closure) } {
                    return Err(Failed);
                }
            }
        }
        Ok(())
    }

    /// The own enumerable properties with string keys.
    fn properties(&mut self, o: Object) -> Outcome {
        let cx = self.cx;
        for key in ok(cx, cx.scope().own_property_keys(o))? {
            let PropertyKey::String(name) = key else { continue };
            let p = ok(cx, cx.scope().get_own_property(o, key.key()))?;
            if !p.is_some_and(|p| p.enumerable) {
                continue;
            }
            let v = ok(cx, cx.scope().get_keyed(o.into(), name.into()))?;
            self.string(name)?;
            self.value(v)?;
        }
        self.tag(Tag::End);
        Ok(())
    }

    fn error(&mut self, o: Object) -> Outcome {
        let cx = self.cx;
        let name = ok(cx, cx.scope().get_named(o.into(), "name"))?;
        let name = match name.as_string() {
            Some(s) => String::from_utf16_lossy(&s.get().units().to_vec()),
            None => String::new(),
        };
        let kind = f::ErrorKind::ALL.iter().position(|k| k.name() == name);
        self.tag(Tag::Error);
        self.out.push(kind.unwrap_or(0) as u8);
        self.string(if kind.is_some() { cx.scope().string(&name) } else { cx.scope().string("Error") })?;
        // Only data properties: getters are not called.
        for field in ERROR_FIELDS {
            let p = ok(cx, cx.scope().get_own_property(o, f::Key::Str(field)))?;
            match p.and_then(|p| p.value()) {
                Some(v) if field == "cause" => self.value(v)?,
                Some(v) => {
                    let s = ok(cx, cx.scope().to_string(v))?;
                    self.string(s)?;
                }
                None => self.tag(Tag::End),
            }
        }
        Ok(())
    }

    /// How far a buffer can grow, and its bytes.
    fn buffer(&mut self, o: Object) -> Outcome {
        let state = o.get().borrow();
        let f::ObjectKind::ArrayBuffer(b) = &state.kind else { unreachable!("a buffer") };
        let Some(bytes) = b.bytes() else {
            return Err(self.host.report(self.cx, root::JS_SCERR_TYPED_ARRAY_DETACHED));
        };
        self.u64(b.max.map_or(NONE, |n| n as u64));
        self.bytes(bytes)
    }

    /// Takes the transferred objects from this realm: buffers lose their bytes, others are the
    /// embedder's to hand over.
    fn transfer(&mut self) -> Outcome {
        for o in std::mem::take(&mut self.transferred) {
            let obj = from_object(o);
            if unsafe { IsArrayBufferObject(obj) } {
                let start = self.out.len();
                self.u32(BUFFER);
                if let Err(failed) = self.buffer(o) {
                    // What is written is read again to free it.
                    self.out.truncate(start);
                    return Err(failed);
                }
                unsafe { detach(self.cx, obj) };
                continue;
            }
            let hook = self.host.callbacks().and_then(|c| c.writeTransfer);
            let Some(write) = hook else {
                return Err(self.host.report(self.cx, root::JS_SCERR_TRANSFERABLE));
            };
            let mut tag = 0;
            let mut ownership = root::JS::TransferableOwnership::SCTAG_TMO_UNFILLED;
            let mut content = ptr::null_mut();
            let mut extra = 0;
            let (raw, closure) = (self.cx.as_raw(), self.host.closure);
            let done = unsafe {
                write(raw, handle(&obj), closure, &mut tag, &mut ownership, &mut content, &mut extra)
            };
            if !done {
                return Err(Failed);
            }
            self.u32(CUSTOM);
            self.u32(tag);
            self.u32(ownership as u32);
            self.u64(content as u64);
            self.u64(extra);
        }
        Ok(())
    }
}

const ERROR_FIELDS: [&str; 3] = ["message", "stack", "cause"];

fn write_clone(
    cx: &Cx,
    v: Value,
    transferable: Value,
    policy: *const root::JS::CloneDataPolicy,
    host: Host,
) -> Outcome<Contents> {
    let _held = cx.raw();
    let out = vec![0; HEADER];
    let mut w = Writer {
        cx,
        out,
        seen: HashMap::new(),
        order: Vec::new(),
        transferred: Vec::new(),
        shared: Vec::new(),
        policy,
        host,
    };
    w.transferables(transferable)?;
    let count = w.transferred.len() as u32;
    w.value(v)?;
    let list = w.out.len();
    let done = w.transfer();
    w.out[0..4].copy_from_slice(&MAGIC);
    w.out[4..8].copy_from_slice(&VERSION.to_le_bytes());
    w.out[8..12].copy_from_slice(&count.to_le_bytes());
    w.out[16..24].copy_from_slice(&(list as u64).to_le_bytes());
    if done.is_err() {
        // What was handed over already belongs to nobody.
        free_transferred(&w.out, host);
        return Err(Failed);
    }
    Ok(Contents { bytes: w.out, shared: SharedObjects(w.shared.into()) })
}

// Reading.

/// What a `JSStructuredCloneReader*` points to.
struct Reader<'a> {
    cx: &'a Cx,
    input: &'a [u8],
    objects: Vec<Value>,
    shared: SharedObjects,
    policy: *const root::JS::CloneDataPolicy,
    host: Host,
}

impl<'a> Reader<'a> {
    fn bad(&self) -> Failed {
        let _ = self.cx.scope().throw(f::ErrorKind::Error, "bad serialized structured data");
        Failed
    }

    fn take(&mut self, n: usize) -> Outcome<&'a [u8]> {
        let (head, rest) = self.input.split_at_checked(n).ok_or_else(|| self.bad())?;
        self.input = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Outcome<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Outcome<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> Outcome<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }

    fn bytes(&mut self) -> Outcome<&'a [u8]> {
        let n = self.u64()? as usize;
        self.take(n)
    }

    fn tag(&mut self) -> Outcome<Tag> {
        let b = self.u8()?;
        Tag::from_u8(b).ok_or_else(|| self.bad())
    }

    /// A value, or none at the end of a list.
    fn value(&mut self) -> Outcome<Option<Value>> {
        let tag = self.tag()?;
        if tag == Tag::End {
            return Ok(None);
        }
        self.tagged(tag).map(Some)
    }

    fn some(&mut self) -> Outcome<Value> {
        self.value()?.ok_or_else(|| self.bad())
    }

    /// The rest of a string after its tag.
    fn string(&mut self) -> Outcome<Str> {
        let n = self.u64()?;
        let (n, narrow) = ((n >> 1) as usize, n & 1 != 0);
        let bytes = self.take(if narrow { n } else { n.saturating_mul(2) })?;
        let a = self.cx.scope();
        if narrow {
            return Ok(a.string(std::str::from_utf8(bytes).map_err(|_| self.bad())?));
        }
        let units: Vec<u16> =
            bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        Ok(a.string_units(&units))
    }

    fn keep(&mut self, o: Object) -> Value {
        self.objects.push(o.into());
        o.into()
    }

    fn alloc(&mut self, kind: f::ObjectKind<'static>, proto: Object) -> Value {
        let o = f::ObjectData { kind, proto: Some(proto), ..Default::default() };
        let o = o.alloc(self.cx.scope().mc);
        self.keep(o)
    }

    fn properties(&mut self, o: Object) -> Outcome {
        while let Some(name) = self.value()? {
            let v = self.some()?;
            let p = f::Property::data(v);
            ok(self.cx, self.cx.scope().define_keyed(o, name, p))?;
        }
        Ok(())
    }

    fn tagged(&mut self, tag: Tag) -> Outcome<Value> {
        let cx = self.cx;
        let c = cx.scope().context.get();
        Ok(match tag {
            Tag::Undefined => Value::Undefined,
            Tag::Null => Value::Null,
            Tag::False => Value::from(false),
            Tag::True => Value::from(true),
            Tag::Number => Value::from(f64::from_bits(self.u64()?)),
            Tag::BigInt => {
                let text = std::str::from_utf8(self.bytes()?).map_err(|_| self.bad())?;
                let n = text.parse().map_err(|_| self.bad())?;
                cx.scope().bigint(n)
            }
            Tag::String => self.string()?.into(),
            Tag::Again => {
                let i = self.u32()? as usize;
                self.objects.get(i).copied().ok_or_else(|| self.bad())?
            }
            Tag::End => return Err(self.bad()),
            Tag::Object => {
                ok(cx, cx.scope().check_stack())?;
                let o = cx.scope().object();
                let v = self.keep(o);
                self.properties(o)?;
                v
            }
            Tag::Array => {
                ok(cx, cx.scope().check_stack())?;
                let n = self.u32()?;
                let o = cx.scope().array(Vec::new());
                let v = self.keep(o);
                ok(cx, cx.scope().set_named(v, "length", Value::from(f64::from(n))))?;
                self.properties(o)?;
                v
            }
            Tag::Wrapper => {
                let number = self.reserve();
                let v = self.some()?;
                let o: Value = ok(cx, cx.scope().to_object(v))?.into();
                self.objects[number] = o;
                o
            }
            Tag::Date => {
                let t = f64::from_bits(self.u64()?);
                self.alloc(f::ObjectKind::Date(t), c.date_proto)
            }
            Tag::RegExp => {
                let number = self.reserve();
                let args = [self.some()?, self.some()?];
                let v = cx.scope().call(c.regexp_ctor.into(), Value::Undefined, &args);
                let v = ok(cx, v)?;
                self.objects[number] = v;
                v
            }
            Tag::Map | Tag::Set => {
                ok(cx, cx.scope().check_stack())?;
                let n = self.u32()?;
                let entries = Box::new(f::Collection::new(false));
                let v = match tag {
                    Tag::Map => self.alloc(f::ObjectKind::Map(entries), c.map_proto),
                    _ => self.alloc(f::ObjectKind::Set(entries), c.set_proto),
                };
                for _ in 0..n {
                    let k = self.some()?;
                    let item = if tag == Tag::Map { self.some()? } else { k };
                    let o = v.as_object().expect("just made");
                    let mut state = o.get().borrow_mut(cx.scope().mc);
                    let (f::ObjectKind::Map(m) | f::ObjectKind::Set(m)) = &mut state.kind else {
                        unreachable!("just made")
                    };
                    m.set(k, item);
                }
                v
            }
            Tag::Error => {
                ok(cx, cx.scope().check_stack())?;
                let kind = self.u8()? as usize;
                let kind = *f::ErrorKind::ALL.get(kind).ok_or_else(|| self.bad())?;
                let _name = self.some()?;
                let proto = c.error_proto(kind);
                let v = self.alloc(f::ObjectKind::Error(Vec::new()), proto);
                let o = v.as_object().expect("just made");
                for field in ERROR_FIELDS {
                    if let Some(x) = self.value()? {
                        o.define(cx.scope().mc, field, f::Property::hidden(x));
                    }
                }
                v
            }
            Tag::ArrayBuffer => {
                let o = self.buffer()?;
                self.keep(o)
            }
            Tag::TypedArray | Tag::DataView => {
                let element = match tag {
                    Tag::TypedArray => {
                        let i = self.u8()? as usize;
                        Some(*f::ElementKind::ALL.get(i).ok_or_else(|| self.bad())?)
                    }
                    _ => None,
                };
                let number = self.reserve();
                let offset = self.u64()? as usize;
                let length = Some(self.u64()?).filter(|n| *n != NONE).map(|n| n as usize);
                let buffer = self.some()?.as_object().ok_or_else(|| self.bad())?;
                let bytes = match &buffer.get().borrow().kind {
                    f::ObjectKind::ArrayBuffer(b) => b.bytes().map_or(0, |b| b.len()),
                    _ => return Err(self.bad()),
                };
                let size = element.map_or(1, f::ElementKind::size);
                let end = length.unwrap_or(0).checked_mul(size).and_then(|n| n.checked_add(offset));
                if offset % size != 0 || end.is_none_or(|end| end > bytes) {
                    return Err(self.bad());
                }
                let view = f::ViewData { buffer, offset, length };
                let (kind, proto) = match element {
                    Some(k) => {
                        let i = f::ElementKind::ALL.iter().take_while(|x| **x != k).count();
                        (f::ObjectKind::TypedArray(k, view), c.typed_protos[i])
                    }
                    None => (f::ObjectKind::DataView(view), c.data_view_proto),
                };
                let v = self.alloc(kind, proto);
                self.objects.pop();
                self.objects[number] = v;
                v
            }
            Tag::Shared => {
                let i = self.u32()? as usize;
                let shared = self.shared.0.get(i).cloned();
                let (modules, memory) = may_share(self.policy);
                let memory = memory && cx.scope().context.get().shares_memory();
                let mut a = cx.scope();
                let o = match shared.ok_or_else(|| self.bad())? {
                    Shared::Buffer(buffer) if memory => ok(cx, buffer.into_object(&mut a))?,
                    Shared::Wasm(wasm) if if wasm.is_memory() { memory } else { modules } => {
                        wasm.into_object(&mut a).ok_or_else(|| self.bad())?
                    }
                    _ => return Err(self.host.report(cx, root::JS_SCERR_NOT_CLONABLE)),
                };
                self.keep(o)
            }
            Tag::Host => {
                let number = self.reserve();
                let (tag, data) = (self.u32()?, self.u32()?);
                let hook = self.host.callbacks().and_then(|c| c.read);
                let read = hook.ok_or_else(|| self.bad())?;
                let (raw, policy, closure) = (cx.as_raw(), self.policy, self.host.closure);
                let this = ptr::from_mut(self).cast();
                let obj = unsafe { read(raw, this, policy, tag, data, closure) };
                let v = to_object_or_none(obj).ok_or(Failed)?.into();
                self.objects[number] = v;
                v
            }
        })
    }

    /// Takes the number of an object that is made after what it is made of.
    fn reserve(&mut self) -> usize {
        self.objects.push(Value::Undefined);
        self.objects.len() - 1
    }

    fn buffer(&mut self) -> Outcome<Object> {
        let max = Some(self.u64()?).filter(|n| *n != NONE).map(|n| n as usize);
        let bytes = self.bytes()?.to_vec();
        let o = ok(self.cx, new_buffer(self.cx, bytes.into()))?;
        if let f::ObjectKind::ArrayBuffer(b) = &mut o.borrow_mut(self.cx.scope().mc).kind {
            b.max = max;
        }
        Ok(o)
    }

    fn transferred(&mut self, count: u32) -> Outcome {
        for _ in 0..count {
            if self.u32()? == BUFFER {
                let o = self.buffer()?;
                self.keep(o);
                continue;
            }
            let (tag, _ownership) = (self.u32()?, self.u32()?);
            let (content, extra) = (self.u64()? as Data, self.u64()?);
            let hook = self.host.callbacks().and_then(|c| c.readTransfer);
            let invalid = || self.host.report(self.cx, root::JS_SCERR_TRANSFERABLE);
            let Some(read) = hook else { return Err(invalid()) };
            let mut obj = ptr::null_mut();
            let (raw, policy, closure) = (self.cx.as_raw(), self.policy, self.host.closure);
            let this = ptr::from_mut(self).cast();
            let out = handle_mut(&mut obj);
            if !unsafe { read(raw, this, policy, tag, content, extra, closure, out) } {
                if self.cx.scope().mc.exception().is_none() {
                    return Err(self.host.report(self.cx, root::JS_SCERR_TRANSFERABLE));
                }
                return Err(Failed);
            }
            let o = to_object_or_none(obj).ok_or(Failed)?;
            self.keep(o);
        }
        Ok(())
    }
}

fn number(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

/// How many objects the clone transfers, and their list. None if it is no clone of ours.
fn header(bytes: &[u8]) -> Option<(u32, usize)> {
    if bytes.len() < HEADER || bytes[0..4] != MAGIC || number(bytes, 4) != VERSION {
        return None;
    }
    let list = u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")) as usize;
    (HEADER..=bytes.len()).contains(&list).then_some((number(bytes, 8), list))
}

fn read_clone(
    cx: &Cx,
    Contents { bytes, shared }: &mut Contents,
    policy: *const root::JS::CloneDataPolicy,
    host: Host,
) -> Outcome<Value> {
    let _held = cx.raw();
    let mut r = Reader { cx, input: &[], objects: Vec::new(), shared: shared.clone(), policy, host };
    let Some((count, list)) = header(bytes) else { return Err(r.bad()) };
    if count > 0 && std::mem::replace(&mut bytes[READ], 1) != 0 {
        return Err(host.report(cx, root::JS_SCERR_TRANSFERABLE_TWICE));
    }
    let bytes = &*bytes;
    r.input = &bytes[list..];
    r.transferred(count)?;
    r.input = &bytes[HEADER..list];
    r.some()
}

/// Gives the embedder back the objects of a clone that nobody read.
fn free_transferred(bytes: &[u8], host: Host) {
    use root::JS::TransferableOwnership as T;
    let Some(free) = host.callbacks().and_then(|c| c.freeTransfer) else { return };
    let Some((_, list)) = header(bytes) else { return };
    if bytes[READ] != 0 {
        return;
    }
    let mut at = list;
    // Each has at least this much, unless writing it failed.
    while bytes.len().saturating_sub(at) >= 20 {
        let long = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        if number(bytes, at) == BUFFER {
            at = at.saturating_add(20).saturating_add(long(at + 12) as usize);
            continue;
        }
        if bytes.len() - at < 28 {
            return;
        }
        let all = [
            T::SCTAG_TMO_UNFILLED,
            T::SCTAG_TMO_UNOWNED,
            T::SCTAG_TMO_FIRST_OWNED,
            T::SCTAG_TMO_MAPPED_DATA,
            T::SCTAG_TMO_CUSTOM,
        ];
        let owned = number(bytes, at + 8);
        let ownership = all.into_iter().find(|t| *t as u32 == owned).unwrap_or(T::SCTAG_TMO_USER_MIN);
        if owned >= T::SCTAG_TMO_FIRST_OWNED as u32 {
            let (tag, content, extra) = (number(bytes, at + 4), long(at + 12), long(at + 20));
            unsafe { free(tag, ownership, content as Data, extra, host.closure) };
        }
        at += 28;
    }
}

// `JSStructuredCloneData` keeps a `Box<Contents>` of ours in its first word.

unsafe fn storage<'a>(data: *const root::JSStructuredCloneData) -> &'a mut *mut Contents {
    &mut *data.cast_mut().cast()
}

unsafe fn contents<'a>(data: *const root::JSStructuredCloneData) -> &'a mut Contents {
    let place = storage(data);
    if place.is_null() {
        *place = Box::into_raw(Box::default());
    }
    &mut **place
}

unsafe fn clear(data: *mut root::JSStructuredCloneData) {
    let place = storage(data);
    if place.is_null() {
        return;
    }
    let contents = Box::from_raw(std::mem::replace(place, ptr::null_mut()));
    if (*data).ownTransferables_ == root::OwnTransferablePolicy::OwnsTransferablesIfAny {
        free_transferred(&contents.bytes, Host { callbacks: (*data).callbacks_, closure: (*data).closure_ });
    }
    (*data).ownTransferables_ = root::OwnTransferablePolicy::NoTransferables;
}

pub(crate) unsafe fn NewJSAutoStructuredCloneBuffer(
    scope: root::JS::StructuredCloneScope,
    callbacks: *const root::JSStructuredCloneCallbacks,
) -> *mut root::JSAutoStructuredCloneBuffer {
    // Some fields are enums without a zero, so the zeroed memory is filled in place.
    let buffer = Box::<root::JSAutoStructuredCloneBuffer>::new_zeroed();
    let buffer = Box::into_raw(buffer).cast::<root::JSAutoStructuredCloneBuffer>();
    let data = &raw mut (*buffer).data_;
    (&raw mut (*data).scope_).write(scope);
    (&raw mut (*data).callbacks_).write(callbacks);
    (&raw mut (*data).ownTransferables_).write(root::OwnTransferablePolicy::NoTransferables);
    (&raw mut (*buffer).version_).write(root::JS_STRUCTURED_CLONE_VERSION);
    buffer
}

pub(crate) unsafe fn DeleteJSAutoStructuredCloneBuffer(
    buf: *mut root::JSAutoStructuredCloneBuffer,
) {
    clear(&raw mut (*buf).data_);
    drop(Box::from_raw(buf));
}

pub(crate) unsafe fn GetLengthOfJSStructuredCloneData(
    data: *mut root::JSStructuredCloneData,
) -> usize {
    contents(data).bytes.len()
}

pub(crate) unsafe fn CopyJSStructuredCloneData(
    src: *mut root::JSStructuredCloneData,
    dest: *mut u8,
) {
    let bytes = &contents(src).bytes;
    ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
}

pub(crate) unsafe fn WriteBytesToJSStructuredCloneData(
    src: *const u8,
    len: usize,
    dest: *mut root::JSStructuredCloneData,
) -> bool {
    if len > 0 {
        contents(dest).bytes.extend_from_slice(std::slice::from_raw_parts(src, len));
    }
    true
}

pub(crate) unsafe fn JS_WriteStructuredClone(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    data: *mut root::JSStructuredCloneData,
    scope: root::JS::StructuredCloneScope,
    cloneDataPolicy: *const root::JS::CloneDataPolicy,
    optionalCallbacks: *const root::JSStructuredCloneCallbacks,
    closure: Data,
    transferable: root::JS::HandleValue,
) -> bool {
    let host = Host { callbacks: optionalCallbacks, closure };
    let (v, transferable) = (to_value(*v.ptr), to_value(*transferable.ptr));
    let clone = write_clone(Cx::from_raw(cx), v, transferable, cloneDataPolicy, host);
    let Ok(clone) = clone else { return false };
    clear(data);
    *contents(data) = clone;
    (*data).scope_ = scope;
    (*data).callbacks_ = optionalCallbacks;
    (*data).closure_ = closure;
    (*data).ownTransferables_ = root::OwnTransferablePolicy::OwnsTransferablesIfAny;
    true
}

pub(crate) unsafe fn JS_StructuredClone(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    vp: root::JS::MutableHandleValue,
    optionalCallbacks: *const root::JSStructuredCloneCallbacks,
    closure: Data,
) -> bool {
    let host = Host { callbacks: optionalCallbacks, closure };
    let cx = Cx::from_raw(cx);
    let policy = root::JS::CloneDataPolicy {
        allowIntraClusterClonableSharedObjects_: false,
        allowSharedMemoryObjects_: false,
    };
    let copy = write_clone(cx, to_value(*v.ptr), Value::Undefined, &policy, host)
        .and_then(|mut clone| read_clone(cx, &mut clone, &policy, host));
    copy.map(|v| *vp.ptr = from_value(v)).is_ok()
}

pub(crate) unsafe fn JS_ReadStructuredClone(
    cx: *mut root::JSContext,
    data: *const root::JSStructuredCloneData,
    _version: u32,
    _scope: root::JS::StructuredCloneScope,
    vp: root::JS::MutableHandleValue,
    cloneDataPolicy: *const root::JS::CloneDataPolicy,
    optionalCallbacks: *const root::JSStructuredCloneCallbacks,
    closure: Data,
) -> bool {
    let host = Host { callbacks: optionalCallbacks, closure };
    let v = read_clone(Cx::from_raw(cx), contents(data), cloneDataPolicy, host);
    v.map(|v| *vp.ptr = from_value(v)).is_ok()
}

/// See [`crate::rust::shared_objects`].
pub(crate) unsafe fn shared_objects(data: *const root::JSStructuredCloneData) -> SharedObjects {
    contents(data).shared.clone()
}

/// See [`crate::rust::set_shared_objects`].
pub(crate) unsafe fn set_shared_objects(
    data: *mut root::JSStructuredCloneData,
    shared: SharedObjects,
) {
    contents(data).shared = shared;
}

// For the hooks.

pub(crate) unsafe fn JS_WriteUint32PairUnchecked(
    w: *mut root::JSStructuredCloneWriter,
    tag: u32,
    data: u32,
) -> bool {
    let w = &mut *w.cast::<Writer<'_>>();
    w.u32(tag);
    w.u32(data);
    true
}

pub(crate) unsafe fn JS_WriteBytes(
    w: *mut root::JSStructuredCloneWriter,
    p: *const c_void,
    len: usize,
) -> bool {
    if len > 0 {
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), len);
        (*w.cast::<Writer<'_>>()).out.extend_from_slice(bytes);
    }
    true
}

pub(crate) unsafe fn JS_ReadUint32Pair(
    r: *mut root::JSStructuredCloneReader,
    p1: *mut u32,
    p2: *mut u32,
) -> bool {
    let r = &mut *r.cast::<Reader<'_>>();
    let pair = r.u32().and_then(|a| Ok((a, r.u32()?)));
    pair.map(|(a, b)| (*p1, *p2) = (a, b)).is_ok()
}

pub(crate) unsafe fn JS_ReadBytes(
    r: *mut root::JSStructuredCloneReader,
    p: *mut c_void,
    len: usize,
) -> bool {
    let bytes = (*r.cast::<Reader<'_>>()).take(len);
    bytes.map(|b| ptr::copy_nonoverlapping(b.as_ptr(), p.cast(), len)).is_ok()
}
