//! Buffers, views on them, and mapped arguments.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Backing;
use crate::Collect;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum ElementKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl ElementKind {
    pub const ALL: [ElementKind; 12] = [
        ElementKind::Int8,
        ElementKind::Uint8,
        ElementKind::Uint8Clamped,
        ElementKind::Int16,
        ElementKind::Uint16,
        ElementKind::Int32,
        ElementKind::Uint32,
        ElementKind::Float16,
        ElementKind::Float32,
        ElementKind::Float64,
        ElementKind::BigInt64,
        ElementKind::BigUint64,
    ];

    pub fn size(self) -> usize {
        match self {
            ElementKind::Int8 | ElementKind::Uint8 | ElementKind::Uint8Clamped => 1,
            ElementKind::Int16 | ElementKind::Uint16 | ElementKind::Float16 => 2,
            ElementKind::Int32 | ElementKind::Uint32 | ElementKind::Float32 => 4,
            ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ElementKind::Int8 => "Int8Array",
            ElementKind::Uint8 => "Uint8Array",
            ElementKind::Uint8Clamped => "Uint8ClampedArray",
            ElementKind::Int16 => "Int16Array",
            ElementKind::Uint16 => "Uint16Array",
            ElementKind::Int32 => "Int32Array",
            ElementKind::Uint32 => "Uint32Array",
            ElementKind::Float16 => "Float16Array",
            ElementKind::Float32 => "Float32Array",
            ElementKind::Float64 => "Float64Array",
            ElementKind::BigInt64 => "BigInt64Array",
            ElementKind::BigUint64 => "BigUint64Array",
        }
    }

    pub fn view_name(self) -> &'static str {
        match self {
            ElementKind::Int8 => "Int8",
            ElementKind::Uint8 | ElementKind::Uint8Clamped => "Uint8",
            ElementKind::Int16 => "Int16",
            ElementKind::Uint16 => "Uint16",
            ElementKind::Int32 => "Int32",
            ElementKind::Uint32 => "Uint32",
            ElementKind::Float16 => "Float16",
            ElementKind::Float32 => "Float32",
            ElementKind::Float64 => "Float64",
            ElementKind::BigInt64 => "BigInt64",
            ElementKind::BigUint64 => "BigUint64",
        }
    }

    pub fn is_bigint(self) -> bool {
        matches!(self, ElementKind::BigInt64 | ElementKind::BigUint64)
    }
}

#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct BufferData {
    bytes: Option<Backing>,
    pub max: Option<usize>,
    pub shared: bool,
    immutable: bool,
    wasm_memory: bool,
    pinned: bool,
    charge: Option<crate::ExternalCharge>,
}

impl BufferData {
    /// A buffer owning `bytes`, counted in its heap's use by `charge` (from [`crate::Scope::charge_external`] for the length of `bytes`) until the buffer is
    /// collected or detached.
    pub fn new(bytes: Backing, max: Option<usize>, shared: bool, charge: crate::ExternalCharge) -> Self {
        Self { bytes: Some(bytes), max, shared, immutable: false, wasm_memory: false, pinned: false, charge: Some(charge) }
    }

    pub fn new_immutable(bytes: Vec<u8>, charge: crate::ExternalCharge) -> Self {
        Self { bytes: Some(bytes.into()), max: None, shared: false, immutable: true, wasm_memory: false, pinned: false, charge: Some(charge) }
    }

    /// A view of a WebAssembly memory, which counts its bytes itself.
    pub fn for_wasm_memory(bytes: Backing) -> Self {
        Self { bytes: Some(bytes), max: None, shared: false, immutable: false, wasm_memory: true, pinned: false, charge: None }
    }

    /// The bytes of a WebAssembly memory that several threads have, which counts them itself.
    pub fn for_shared_wasm_memory(bytes: crate::SharedBytes) -> Self {
        Self { bytes: Some(bytes.into()), max: None, shared: true, immutable: false, wasm_memory: true, pinned: false, charge: None }
    }

    pub fn is_detachable(&self) -> bool {
        !self.shared && !self.immutable && !self.wasm_memory && !self.pinned
    }

    /// Only the embedder may detach a pinned buffer, after unpinning it: its bytes belong to something else, as those of a mapped WebGPU buffer do. It is the
    /// standard's `[[ArrayBufferDetachKey]]`.
    pub fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn is_immutable(&self) -> bool {
        self.immutable
    }

    pub fn bytes(&self) -> Option<&Backing> {
        self.bytes.as_ref()
    }

    pub fn bytes_mut(&mut self) -> Option<&mut Backing> {
        if self.immutable { None } else { self.bytes.as_mut() }
    }

    /// Take the bytes out of a detachable buffer, giving back their charge: whoever adopts them charges them again.
    pub fn detach(&mut self) -> Option<Backing> {
        if !self.is_detachable() {
            return None;
        }
        self.charge = None;
        super::bytes_moved();
        self.bytes.take()
    }

    /// As [`BufferData::detach`], keeping the charge with the bytes for a new buffer that adopts them in the same heap.
    pub fn detach_charged(&mut self) -> Option<(Backing, crate::ExternalCharge)> {
        if !self.is_detachable() || self.bytes.is_none() || self.charge.is_none() {
            return None;
        }
        super::bytes_moved();
        Some((self.bytes.take()?, self.charge.take()?))
    }

    /// Make room to resize the bytes to `len` (see [`Backing::reserve`]).
    pub fn reserve(&mut self, len: usize) -> bool {
        super::bytes_moved();
        !self.immutable && self.bytes.as_mut().is_some_and(|b| b.reserve(len))
    }

    pub fn detach_wasm_memory(&mut self) {
        if self.wasm_memory && !self.shared {
            super::bytes_moved();
            self.bytes = None;
        }
    }

    /// Resize the bytes to `len`. `more` is the charge for the bytes it grows by (from [`crate::Scope::charge_external`], none to shrink); shrinking gives
    /// bytes back. False, and nothing changed, when the bytes cannot take that length (external bytes, a shared memory past its maximum, or no memory for
    /// more bytes).
    pub fn resize(&mut self, len: usize, more: crate::ExternalCharge) -> bool {
        let Some(bytes) = self.bytes.as_mut().filter(|_| !self.immutable) else { return false };
        super::bytes_moved();
        if !bytes.resize(len) {
            return false;
        }
        if let Some(charge) = &mut self.charge {
            charge.merge(more);
            charge.release(charge.bytes().saturating_sub(len));
        }
        true
    }
}

/// A `SharedArrayBuffer` on its way to another thread, which gets one with the same bytes.
#[derive(Clone)]
pub struct SharedBuffer {
    bytes: crate::SharedBytes,
    max: Option<usize>,
    wasm_memory: bool,
}

impl SharedBuffer {
    pub fn of(v: crate::Value<'_>) -> Option<Self> {
        let o = v.as_object()?;
        let crate::ObjectKind::ArrayBuffer(data) = &o.borrow().kind else { return None };
        let Some(Backing::Shared(bytes)) = data.bytes().filter(|_| data.shared) else { return None };
        Some(Self { bytes: bytes.clone(), max: data.max, wasm_memory: data.wasm_memory })
    }

    pub fn into_object<'scope>(self, a: &mut crate::Scope<'scope, '_>) -> Result<JsObject<'scope>, crate::Error> {
        let data = if self.wasm_memory {
            BufferData::for_shared_wasm_memory(self.bytes)
        } else {
            let charge = a.charge_external(self.bytes.len())?;
            BufferData::new(self.bytes.into(), self.max, true, charge)
        };
        let kind = crate::ObjectKind::ArrayBuffer(alloc::boxed::Box::new(data));
        Ok(crate::ObjectData { kind, proto: Some(a.context.shared_array_buffer_proto), ..crate::ObjectData::default() }.alloc(a.mc))
    }
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct ViewData<'scope> {
    pub buffer: JsObject<'scope>,
    pub offset: usize,
    pub length: Option<usize>,
}

#[derive(Clone, Debug, Collect)]
#[collect(no_drop)]
pub struct ArgumentsMap<'scope> {
    pub env: JsEnv<'scope>,
    pub slots: Vec<Option<u16>>,
}
