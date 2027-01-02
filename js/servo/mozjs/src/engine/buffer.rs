/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! ArrayBuffers and their views.
//!
//! The bytes stay in place until the buffer is resized or detached, also when its object is
//! moved. Contents that Rust passes in or takes out are `malloc` memory, as SpiderMonkey's are.

use super::*;

type HandleObject = root::JS::HandleObject;

/// Also of an object behind a wrapper, as buffers and views may be of another compartment. An opaque
/// one hides its object from scripts but not from the embedder, as in SpiderMonkey: Servo reads in
/// the page's compartment what an extension's script made for a DOM object.
fn kind_of<R>(obj: *mut root::JSObject, f: impl FnOnce(&f::ObjectKind<'static>) -> Option<R>) -> Option<R> {
    if obj.is_null() {
        return None;
    }
    let obj = unsafe { UnwrapObjectStatic(obj) };
    f(&to_object(obj).get().borrow().kind)
}

/// A typed array or DataView: its element kind, if it has one, and what it views.
fn view(obj: *mut root::JSObject) -> Option<(Option<f::ElementKind>, f::ViewData<'static>)> {
    kind_of(obj, |k| match k {
        f::ObjectKind::TypedArray(k, v) => Some((Some(*k), *v)),
        f::ObjectKind::DataView(v) => Some((None, *v)),
        _ => None,
    })
}

/// The bytes of a view: where they start and how many they are (none if it is out of bounds).
fn view_bytes(obj: *mut root::JSObject) -> Option<(*mut u8, usize)> {
    let (kind, view) = view(obj)?;
    let size = kind.map_or(1, f::ElementKind::size);
    let length = Scope::view_length(&view, size).unwrap_or(0) * size;
    let (start, _) = buffer_bytes(from_object(view.buffer))?;
    Some((if start.is_null() { start } else { start.wrapping_add(view.offset) }, length))
}

/// The bytes of a buffer; none if it is detached.
fn buffer_bytes(obj: *mut root::JSObject) -> Option<(*mut u8, usize)> {
    kind_of(obj, |k| {
        let f::ObjectKind::ArrayBuffer(b) = k else { return None };
        Some(b.bytes().map_or((ptr::null_mut(), 0), |b| (b.as_ptr().cast_mut(), b.len())))
    })
}

fn is_buffer(obj: *mut root::JSObject, shared: bool) -> bool {
    let shares = kind_of(obj, |k| match k {
        f::ObjectKind::ArrayBuffer(b) => Some(b.shared),
        _ => None,
    });
    shares == Some(shared)
}

fn shares(obj: *mut root::JSObject) -> bool {
    let buffer = view(obj).map_or(obj, |(_, v)| from_object(v.buffer));
    is_buffer(buffer, true)
}

fn only(obj: *mut root::JSObject, is: bool) -> *mut root::JSObject {
    if is { obj } else { ptr::null_mut() }
}

pub(crate) unsafe fn IsArrayBufferObject(obj: *mut root::JSObject) -> bool {
    is_buffer(UnwrapObjectStatic(obj), false)
}

pub(crate) unsafe fn UnwrapArrayBuffer(obj: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(obj);
    only(obj, is_buffer(obj, false))
}

/// Of an `ArrayBuffer` or a `SharedArrayBuffer`.
pub(crate) unsafe fn unwrap_any_buffer(obj: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(obj);
    only(obj, is_buffer(obj, false) || is_buffer(obj, true))
}

pub(crate) unsafe fn UnwrapArrayBufferView(obj: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(obj);
    only(obj, view(obj).is_some())
}

pub(crate) unsafe fn JS_IsArrayBufferViewObject(obj: *mut root::JSObject) -> bool {
    view(UnwrapObjectStatic(obj)).is_some()
}

pub(crate) unsafe fn JS_IsTypedArrayObject(obj: *mut root::JSObject) -> bool {
    view(UnwrapObjectStatic(obj)).is_some_and(|(k, _)| k.is_some())
}

pub(crate) unsafe fn IsDetachedArrayBufferObject(obj: *mut root::JSObject) -> bool {
    kind_of(obj, |k| match k {
        f::ObjectKind::ArrayBuffer(b) => Some(b.bytes().is_none()),
        _ => None,
    }) == Some(true)
}

pub(crate) unsafe fn GetArrayBufferByteLength(obj: *mut root::JSObject) -> usize {
    buffer_bytes(obj).map_or(0, |(_, n)| n)
}

unsafe fn give<T>(
    obj: *mut root::JSObject,
    bytes: Option<(*mut u8, usize)>,
    length: *mut usize,
    shared: *mut bool,
    data: *mut *mut T,
) {
    let (start, n) = bytes.expect("an array buffer or a view of one");
    *length = n / size_of::<T>();
    *shared = shares(obj);
    *data = start.cast();
}

pub(crate) unsafe fn GetArrayBufferLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u8,
) {
    give(obj, buffer_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn GetArrayBufferViewLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u8,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn JS_GetArrayBufferViewByteLength(obj: *mut root::JSObject) -> usize {
    view_bytes(obj).map_or(0, |(_, n)| n)
}

pub(crate) unsafe fn JS_GetArrayBufferViewByteOffset(obj: *mut root::JSObject) -> usize {
    let in_bounds = |k: Option<f::ElementKind>, v: &f::ViewData<'static>| {
        Scope::view_length(v, k.map_or(1, f::ElementKind::size)).is_some()
    };
    view(obj).filter(|(k, v)| in_bounds(*k, v)).map_or(0, |(_, v)| v.offset)
}

pub(crate) unsafe fn JS_GetTypedArrayLength(obj: *mut root::JSObject) -> usize {
    match view(UnwrapObjectStatic(obj)) {
        Some((Some(k), v)) => Scope::view_length(&v, k.size()).unwrap_or(0),
        _ => 0,
    }
}

pub(crate) unsafe fn JS_GetTypedArraySharedness(obj: *mut root::JSObject) -> bool {
    shares(obj)
}

pub(crate) unsafe fn JS_GetArrayBufferViewType(obj: *mut root::JSObject) -> root::JS::Scalar::Type {
    use f::ElementKind as K;
    use root::JS::Scalar::Type as T;
    match view(UnwrapObjectStatic(obj)) {
        Some((Some(k), _)) => match k {
            K::Int8 => T::Int8,
            K::Uint8 => T::Uint8,
            K::Uint8Clamped => T::Uint8Clamped,
            K::Int16 => T::Int16,
            K::Uint16 => T::Uint16,
            K::Int32 => T::Int32,
            K::Uint32 => T::Uint32,
            K::Float16 => T::Float16,
            K::Float32 => T::Float32,
            K::Float64 => T::Float64,
            K::BigInt64 => T::BigInt64,
            K::BigUint64 => T::BigUint64,
        },
        _ => T::MaxTypedArrayViewType,
    }
}

pub(crate) unsafe fn JS_GetArrayBufferViewBuffer(
    cx: *mut root::JSContext,
    obj: HandleObject,
    isSharedMemory: *mut bool,
) -> *mut root::JSObject {
    let Some((_, view)) = view(*obj.ptr) else {
        let _ = Cx::from_raw(cx).scope().throw(f::ErrorKind::Type, "not a view of an ArrayBuffer");
        return ptr::null_mut();
    };
    *isSharedMemory = shares(*obj.ptr);
    let mut buffer = from_object(view.buffer);
    if JS_WrapObject(cx, handle_mut(&mut buffer)) { buffer } else { ptr::null_mut() }
}

/// `malloc` memory that a buffer owns.
struct Malloced(*mut c_void);

unsafe impl Send for Malloced {}

impl Drop for Malloced {
    fn drop(&mut self) {
        unsafe { libc::free(self.0) };
    }
}

/// Memory of the embedder's that a buffer uses.
struct Foreign {
    contents: *mut c_void,
    free: root::JS::BufferContentsFreeFunc,
    data: *mut c_void,
}

unsafe impl Send for Foreign {}

impl Drop for Foreign {
    fn drop(&mut self) {
        if let Some(free) = self.free {
            unsafe { free(self.contents, self.data) };
        }
    }
}

pub(crate) fn new_buffer(cx: &Cx, bytes: f::Backing) -> Result<Object, f::Error> {
    let a = cx.scope();
    let charge = a.charge_external(bytes.len())?;
    let data = f::BufferData::new(bytes, None, false, charge);
    let kind = f::ObjectKind::ArrayBuffer(Box::new(data));
    let proto = Some(a.context.array_buffer_proto);
    Ok(f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc))
}

fn zeroed(cx: &Cx, n: usize) -> Result<Object, f::Error> {
    let bytes = f::Backing::zeroed(n);
    let failed = || cx.scope().throw(f::ErrorKind::Range, "Array buffer allocation failed");
    new_buffer(cx, bytes.ok_or_else(failed)?)
}

unsafe fn made(cx: &Cx, r: Result<Object, f::Error>) -> *mut root::JSObject {
    cx.checked(r).map_or(ptr::null_mut(), from_object)
}

pub(crate) unsafe fn NewArrayBuffer(cx: *mut root::JSContext, nbytes: usize) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    made(cx, zeroed(cx, nbytes))
}

pub(crate) unsafe fn NewArrayBufferWithContents(
    cx: *mut root::JSContext,
    nbytes: usize,
    contents: *mut c_void,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let owner = Box::new(Malloced(contents));
    let bytes = f::External::from_raw(contents.cast(), nbytes, owner);
    made(cx, new_buffer(cx, bytes.into()))
}

pub(crate) unsafe fn NewExternalArrayBuffer(
    cx: *mut root::JSContext,
    nbytes: usize,
    contents: *mut c_void,
    freeFunc: root::JS::BufferContentsFreeFunc,
    freeUserData: *mut c_void,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let owner = Box::new(Foreign { contents, free: freeFunc, data: freeUserData });
    let bytes = f::External::from_raw(contents.cast(), nbytes, owner);
    made(cx, new_buffer(cx, bytes.into()))
}

pub(crate) unsafe fn detach(cx: &Cx, obj: *mut root::JSObject) -> Option<f::Backing> {
    let object = to_object(UnwrapObjectStatic(obj));
    let mut state = object.get().borrow_mut(cx.scope().mc);
    let f::ObjectKind::ArrayBuffer(b) = &mut state.kind else { return None };
    b.detach()
}

/// Scripts can no longer detach or transfer this buffer. `DetachArrayBuffer` still can.
pub(crate) unsafe fn pin(cx: &Cx, obj: *mut root::JSObject, pinned: bool) {
    let object = to_object(UnwrapObjectStatic(obj));
    if let f::ObjectKind::ArrayBuffer(b) = &mut object.get().borrow_mut(cx.scope().mc).kind {
        b.set_pinned(pinned);
    }
}

pub(crate) unsafe fn DetachArrayBuffer(cx: *mut root::JSContext, obj: HandleObject) -> bool {
    let cx = Cx::from_raw(cx);
    pin(cx, *obj.ptr, false);
    if detach(cx, *obj.ptr).is_some() || IsDetachedArrayBufferObject(*obj.ptr) {
        return true;
    }
    let _ = cx.scope().throw(f::ErrorKind::Type, "this ArrayBuffer cannot be detached");
    false
}

pub(crate) unsafe fn HasDefinedArrayBufferDetachKey(
    _: *mut root::JSContext,
    obj: HandleObject,
    isDefined: *mut bool,
) -> bool {
    let object = to_object(UnwrapObjectStatic(*obj.ptr));
    *isDefined = match &object.get().borrow().kind {
        f::ObjectKind::ArrayBuffer(b) => b.is_pinned(),
        _ => false,
    };
    true
}

/// The caller frees the bytes with `free`, or gives them to `NewArrayBufferWithContents`.
pub(crate) unsafe fn StealArrayBufferContents(
    cx: *mut root::JSContext,
    obj: HandleObject,
) -> *mut c_void {
    let cx = Cx::from_raw(cx);
    let Some(mut bytes) = detach(cx, *obj.ptr) else {
        let _ = cx.scope().throw(f::ErrorKind::Type, "this ArrayBuffer cannot be detached");
        return ptr::null_mut();
    };
    // Memory that `NewArrayBufferWithContents` got goes on without a copy. A stream hands the same
    // buffer over at each read: with 27 MB of it, every one of hundreds of reads took 30 ms.
    if let f::Backing::External(external) = &mut bytes {
        if let Some(owner) = external.owner_mut::<Malloced>() {
            return std::mem::replace(&mut owner.0, ptr::null_mut());
        }
    }
    let copy = libc::malloc(bytes.len().max(1));
    assert!(!copy.is_null(), "out of memory");
    ptr::copy_nonoverlapping(bytes.as_ptr(), copy.cast(), bytes.len());
    copy
}

pub(crate) unsafe fn ArrayBufferClone(
    cx: *mut root::JSContext,
    srcBuffer: HandleObject,
    srcByteOffset: usize,
    srcLength: usize,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let (start, n) = buffer_bytes(*srcBuffer.ptr).expect("a buffer");
    if srcByteOffset.checked_add(srcLength).is_none_or(|end| end > n) {
        out_of_bounds(cx);
        return ptr::null_mut();
    }
    let mut bytes = Vec::with_capacity(srcLength);
    if srcLength != 0 {
        bytes.extend_from_slice(std::slice::from_raw_parts(start.add(srcByteOffset), srcLength));
    }
    made(cx, new_buffer(cx, bytes.into()))
}

/// Throws; false, for natives to return.
fn out_of_bounds(cx: &Cx) -> bool {
    let _ = cx.scope().throw(f::ErrorKind::Range, "offset is out of bounds");
    false
}

pub(crate) unsafe fn ArrayBufferCopyData(
    cx: *mut root::JSContext,
    toBlock: HandleObject,
    toIndex: usize,
    fromBlock: HandleObject,
    fromIndex: usize,
    count: usize,
) -> bool {
    let (to, to_len) = buffer_bytes(*toBlock.ptr).expect("a buffer");
    let (from, from_len) = buffer_bytes(*fromBlock.ptr).expect("a buffer");
    let fits = |at: usize, n| at.checked_add(count).is_some_and(|end| end <= n);
    if !fits(toIndex, to_len) || !fits(fromIndex, from_len) {
        return out_of_bounds(Cx::from_raw(cx));
    }
    if count != 0 {
        ptr::copy(from.add(fromIndex), to.add(toIndex), count);
    }
    true
}

unsafe fn new_view(
    cx: *mut root::JSContext,
    kind: f::ElementKind,
    buffer: HandleObject,
    offset: usize,
    length: i64,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    let index = f::ElementKind::ALL.iter().position(|k| *k == kind).expect("listed");
    let ctor = a.context.typed_ctors[index].into();
    let mut args = vec![to_object(*buffer.ptr).into(), Value::from(offset as f64)];
    // As the constructor: without a length, the array goes to the end.
    if length >= 0 {
        args.push(Value::from(length as f64));
    }
    let r = a.construct(ctor, &args, ctor);
    cx.checked(r).map_or(ptr::null_mut(), |v| from_value(v).to_object())
}

unsafe fn new_array(cx: *mut root::JSContext, kind: f::ElementKind, n: usize) -> *mut root::JSObject {
    let engine = Cx::from_raw(cx);
    let Some(size) = n.checked_mul(kind.size()) else {
        let _ = engine.scope().throw(f::ErrorKind::Range, "invalid typed array length");
        return ptr::null_mut();
    };
    let buffer = made(engine, zeroed(engine, size));
    if buffer.is_null() {
        return buffer;
    }
    new_view(cx, kind, handle(&buffer), 0, n as i64)
}

pub(crate) unsafe fn JS_NewDataView(
    cx: *mut root::JSContext,
    buffer: HandleObject,
    byteOffset: usize,
    byteLength: usize,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    if buffer_bytes(*buffer.ptr).is_none_or(|(_, n)| byteOffset.checked_add(byteLength).is_none_or(|end| end > n)) {
        let _ = a.throw(f::ErrorKind::Range, "invalid DataView length");
        return ptr::null_mut();
    }
    let view = f::ViewData { buffer: to_object(*buffer.ptr), offset: byteOffset, length: Some(byteLength) };
    let kind = f::ObjectKind::DataView(view);
    let proto = Some(a.context.data_view_proto);
    from_object(f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc))
}

pub(crate) unsafe fn JS_NewInt8ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Int8, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewInt8Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Int8, nelements)
}

pub(crate) unsafe fn JS_NewUint8ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Uint8, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewUint8Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Uint8, nelements)
}

pub(crate) unsafe fn JS_NewUint8ClampedArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Uint8Clamped, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewUint8ClampedArray(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Uint8Clamped, nelements)
}

pub(crate) unsafe fn JS_NewInt16ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Int16, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewInt16Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Int16, nelements)
}

pub(crate) unsafe fn JS_NewUint16ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Uint16, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewUint16Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Uint16, nelements)
}

pub(crate) unsafe fn JS_NewInt32ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Int32, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewInt32Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Int32, nelements)
}

pub(crate) unsafe fn JS_NewUint32ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Uint32, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewUint32Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Uint32, nelements)
}

pub(crate) unsafe fn JS_NewFloat16ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Float16, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewFloat16Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Float16, nelements)
}

pub(crate) unsafe fn JS_NewFloat32ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Float32, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewFloat32Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Float32, nelements)
}

pub(crate) unsafe fn JS_NewFloat64ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::Float64, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewFloat64Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::Float64, nelements)
}

pub(crate) unsafe fn JS_NewBigInt64ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::BigInt64, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewBigInt64Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::BigInt64, nelements)
}

pub(crate) unsafe fn JS_NewBigUint64ArrayWithBuffer(
    cx: *mut root::JSContext,
    arrayBuffer: HandleObject,
    byteOffset: usize,
    length: i64,
) -> *mut root::JSObject {
    new_view(cx, f::ElementKind::BigUint64, arrayBuffer, byteOffset, length)
}

pub(crate) unsafe fn JS_NewBigUint64Array(
    cx: *mut root::JSContext,
    nelements: usize,
) -> *mut root::JSObject {
    new_array(cx, f::ElementKind::BigUint64, nelements)
}

pub(crate) unsafe fn UnwrapInt8Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Int8)))
}

pub(crate) unsafe fn GetInt8ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut i8,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapUint8Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Uint8)))
}

pub(crate) unsafe fn GetUint8ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u8,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapUint8ClampedArray(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Uint8Clamped)))
}

pub(crate) unsafe fn GetUint8ClampedArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u8,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapInt16Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Int16)))
}

pub(crate) unsafe fn GetInt16ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut i16,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapUint16Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Uint16)))
}

pub(crate) unsafe fn GetUint16ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u16,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapInt32Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Int32)))
}

pub(crate) unsafe fn GetInt32ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut i32,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapUint32Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Uint32)))
}

pub(crate) unsafe fn GetUint32ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut u32,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapFloat32Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Float32)))
}

pub(crate) unsafe fn GetFloat32ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut f32,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn UnwrapFloat64Array(maybeWrapped: *mut root::JSObject) -> *mut root::JSObject {
    let obj = UnwrapObjectStatic(maybeWrapped);
    only(obj, view(obj).is_some_and(|(k, _)| k == Some(f::ElementKind::Float64)))
}

pub(crate) unsafe fn GetFloat64ArrayLengthAndData(
    obj: *mut root::JSObject,
    length: *mut usize,
    isSharedMemory: *mut bool,
    data: *mut *mut f64,
) {
    give(obj, view_bytes(obj), length, isSharedMemory, data);
}

pub(crate) unsafe fn GetArrayBufferData(
    obj: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut u8 {
    *isSharedMemory = shares(obj);
    buffer_bytes(obj).map_or(ptr::null_mut(), |(start, _)| start)
}

pub(crate) unsafe fn ArrayBufferHasData(obj: *mut root::JSObject) -> bool {
    !IsDetachedArrayBufferObject(obj)
}

pub(crate) unsafe fn JS_GetTypedArrayByteLength(obj: *mut root::JSObject) -> usize {
    JS_GetArrayBufferViewByteLength(UnwrapObjectStatic(obj))
}

pub(crate) unsafe fn JS_GetInt8ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut i8 {
    view_data(UnwrapInt8Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetUint8ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut u8 {
    view_data(UnwrapUint8Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetUint8ClampedArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut u8 {
    view_data(UnwrapUint8ClampedArray(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetInt16ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut i16 {
    view_data(UnwrapInt16Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetUint16ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut u16 {
    view_data(UnwrapUint16Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetInt32ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut i32 {
    view_data(UnwrapInt32Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetUint32ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut u32 {
    view_data(UnwrapUint32Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetFloat32ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut f32 {
    view_data(UnwrapFloat32Array(maybeWrapped), isSharedMemory).cast()
}

pub(crate) unsafe fn JS_GetFloat64ArrayData(
    maybeWrapped: *mut root::JSObject,
    isSharedMemory: *mut bool,
    _: *const root::JS::AutoRequireNoGC,
) -> *mut f64 {
    view_data(UnwrapFloat64Array(maybeWrapped), isSharedMemory).cast()
}

unsafe fn view_data(view: *mut root::JSObject, shared: *mut bool) -> *mut u8 {
    if view.is_null() {
        return ptr::null_mut();
    }
    *shared = shares(view);
    view_bytes(view).map_or(ptr::null_mut(), |(start, _)| start)
}
