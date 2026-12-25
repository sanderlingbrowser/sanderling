use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use j8bytecode::{Constant, Insn, Op, WasmRefType, WasmStorageType, WasmValType};
use j8framework::paragc::WORD_POINTER_MIN;
use j8framework::{Collect, IsoCell, Mutation, ScopeLocal, WordSlot};

use super::entity::{Ptr, WasmInstance, WasmTag};
use super::types::{Field, Hierarchy, Layout};
use super::{Slot, WasmStore, WasmTrap};

const I31_TAG: u64 = 1 << 62;
const HOST_TAG: u64 = 1 << 61;
const I31_MASK: u64 = (1 << 31) - 1;
const I31_SIGN: u32 = 1 << 30;
const HOST_MASK: u64 = HOST_TAG - 1;
const BYTE_MASK: u64 = 0xff;
const SHORT_MASK: u64 = 0xffff;
const EXCEPTION: u32 = u32::MAX;
pub const BOX: u32 = u32::MAX - 1;

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmObject<'scope> {
    head: u32,
    len: u32,
    aux: WordSlot<'scope>,
    js: WordSlot<'scope>,
    refs: Box<[WordSlot<'scope>]>,
    data: Box<[IsoCell<u64>]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Null,
    I31(i32),
    Host(u32),
    Object(u64),
    Func(u64),
    Js(u64),
}

impl Word {
    pub fn decode(w: u64, h: Hierarchy) -> Self {
        match w {
            0 => Self::Null,
            _ if h == Hierarchy::Func => Self::Func(w),
            _ if Ptr::is_wasm(w) => Self::Object(w),
            _ if w >= WORD_POINTER_MIN => Self::Js(w),
            _ if w & I31_TAG != 0 => {
                let v = u32::try_from(w & I31_MASK).unwrap_or(0);
                Self::I31(if v & I31_SIGN == 0 { v.cast_signed() } else { (v | !u32::try_from(I31_MASK).unwrap_or(0)).cast_signed() })
            }
            _ => Self::Host(u32::try_from(w & HOST_MASK).unwrap_or(u32::MAX)),
        }
    }
}

impl From<Word> for u64 {
    fn from(w: Word) -> Self {
        match w {
            Word::Null => 0,
            Word::I31(v) => I31_TAG | (u64::from(v.cast_unsigned()) & I31_MASK),
            Word::Host(n) => HOST_TAG | u64::from(n),
            Word::Object(w) | Word::Func(w) | Word::Js(w) => w,
        }
    }
}

impl<'scope> WasmObject<'scope> {
    pub fn get(w: u64) -> Option<&'scope Self> {
        Ptr::get(w)
    }

    pub fn head(&self) -> u32 {
        self.head
    }

    pub fn aux(&self) -> u64 {
        self.aux.get()
    }

    pub fn js(&self) -> &WordSlot<'scope> {
        &self.js
    }

    pub fn length(&self) -> u32 {
        self.len
    }

    pub fn is_box(&self) -> bool {
        self.head == BOX
    }

    pub fn boxed(&self) -> u64 {
        self.data.first().map_or(0, IsoCell::get)
    }

    pub fn boxed_value(mc: &Mutation<'scope>, bits: u64) -> u64 {
        Ptr::of(mc.alloc(Self { head: BOX, len: 0, aux: WordSlot::new(0), js: WordSlot::new(0), refs: Box::new([]), data: Box::new([IsoCell::new(bits)]) }))
    }

    /// Words that an array may have in all: 1 GB.
    const MOST_WORDS: usize = 1 << 27;

    fn make(mc: &Mutation<'scope>, head: u32, aux: u64, len: u32, layout: &Layout) -> Result<u64, WasmTrap> {
        fn fill<T>(each: u32, n: u32, make: impl Fn() -> T) -> Option<Box<[T]>> {
            let n = (each as usize).checked_mul(n as usize).filter(|&n| n <= WasmObject::MOST_WORDS)?;
            let mut all = alloc::vec::Vec::new();
            all.try_reserve_exact(n).ok()?;
            all.extend((0..n).map(|_| make()));
            Some(all.into_boxed_slice())
        }
        let n = len.max(1);
        let refs = fill(layout.refs, n, || WordSlot::new(0)).ok_or(WasmTrap::ArrayTooLarge)?;
        let data = fill(layout.words, n, || IsoCell::new(0)).ok_or(WasmTrap::ArrayTooLarge)?;
        Ok(Ptr::of(mc.alloc(Self { head, len, aux: WordSlot::new(aux), js: WordSlot::new(0), refs, data })))
    }

    /// Fails for an array that is too large.
    pub fn alloc(mc: &Mutation<'scope>, head: u32, len: u32, layout: &Layout) -> Result<u64, WasmTrap> {
        Self::make(mc, head, 0, len, layout)
    }

    pub fn exception(mc: &Mutation<'scope>, tag: ScopeLocal<'scope, WasmTag<'scope>>, layout: &Layout) -> Result<u64, WasmTrap> {
        Self::make(mc, EXCEPTION, Ptr::of(tag), 1, layout)
    }

    fn at(f: Field, i: u32, layout: &Layout) -> usize {
        (f.index + i * if f.is_ref { layout.refs } else { layout.words }) as usize
    }

    pub fn read(&self, f: Field, i: u32, layout: &Layout) -> (u64, u128) {
        let at = Self::at(f, i, layout);
        if f.is_ref {
            (self.refs[at].get(), 0)
        } else if f.is_vector() {
            let (lo, hi) = (self.data[at].get(), self.data[at + 1].get());
            (lo, u128::from(lo) | (u128::from(hi) << u64::BITS))
        } else {
            (self.data[at].get(), 0)
        }
    }

    pub fn write(&self, mc: &Mutation<'scope>, f: Field, i: u32, layout: &Layout, (s, v): (u64, u128)) {
        let at = Self::at(f, i, layout);
        match f.storage {
            _ if f.is_ref => self.refs[at].set(mc.gc_scope(), s),
            WasmStorageType::I8 => self.data[at].set(s & BYTE_MASK),
            WasmStorageType::I16 => self.data[at].set(s & SHORT_MASK),
            WasmStorageType::Val(WasmValType::I32 | WasmValType::F32) => self.data[at].set(s & u64::from(u32::MAX)),
            WasmStorageType::Val(WasmValType::V128) => {
                self.data[at].set(u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0));
                self.data[at + 1].set(u64::try_from(v >> u64::BITS).unwrap_or(0));
            }
            WasmStorageType::Val(_) => self.data[at].set(s),
        }
    }
}

pub struct Objects<'a, 'b, 'scope> {
    pub store: &'a mut WasmStore<'b, 'scope>,
    pub fp: usize,
    pub instance: &'scope WasmInstance<'scope>,
    pub code: &'a j8bytecode::Code,
}

impl Objects<'_, '_, '_> {
    fn word(&self, r: usize) -> u64 {
        self.store.stack[self.fp + r]
    }

    /// The value in register `r`, of field `f`'s width.
    fn get(&self, r: usize, f: Field) -> (u64, u128) {
        let lo = self.word(r);
        if f.is_vector() { (lo, u128::from(lo) | (u128::from(self.word(r + 1)) << u64::BITS)) } else { (lo, 0) }
    }

    fn set_word(&mut self, r: usize, w: u64) {
        self.store.stack[self.fp + r] = w;
    }

    fn set(&mut self, r: usize, f: Field, (s, v): (u64, u128)) {
        if f.is_vector() {
            self.set_word(r, u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0));
            self.set_word(r + 1, u64::try_from(v >> u64::BITS).unwrap_or(0));
        } else {
            self.set_word(r, s);
        }
    }

    fn width(f: Field) -> usize {
        if f.is_vector() { 2 } else { 1 }
    }

    /// The instance's canonical id of the type index in constant `k`.
    fn ty(&self, k: u16) -> u32 {
        match self.code.constants.get(usize::from(k)) {
            Some(Constant::Type(t)) => self.instance.ty(*t as usize),
            _ => 0,
        }
    }

    fn ref_type(&self, k: u16) -> Option<WasmRefType> {
        match self.code.constants.get(usize::from(k)) {
            Some(Constant::RefType(r)) => Some(*r),
            _ => None,
        }
    }

    fn layout(&self, id: u32) -> Arc<Layout> {
        self.store.registry().get(id).layout.clone()
    }

    fn array(&self, k: u16) -> (u32, Field) {
        let id = self.ty(k);
        (id, self.layout(id).fields[0])
    }

    fn object<'s>(w: u64, null: WasmTrap) -> Result<&'s WasmObject<'s>, WasmTrap> {
        WasmObject::get(w).ok_or(null)
    }

    fn range(len: u32, at: u64, n: u64) -> Result<(u32, u32), WasmTrap> {
        let (at, n) = (Slot(at).u32(), Slot(n).u32());
        match at.checked_add(n) {
            Some(e) if e <= len => Ok((at, n)),
            _ => Err(WasmTrap::OutOfBoundsArray),
        }
    }

    fn unpack(f: Field, s: u64, signed: bool) -> u64 {
        let (bits, mask) = match f.storage {
            WasmStorageType::I8 => (u8::BITS, BYTE_MASK),
            WasmStorageType::I16 => (u16::BITS, SHORT_MASK),
            WasmStorageType::Val(_) => return s,
        };
        let s = s & mask;
        if signed && s >> (bits - 1) != 0 { (s | !mask) & u64::from(u32::MAX) } else { s }
    }

    fn element(f: Field, bytes: &[u8]) -> (u64, u128) {
        let mut b = [0u8; 16];
        b[..bytes.len()].copy_from_slice(bytes);
        let v = u128::from_le_bytes(b);
        (u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0), if f.is_vector() { v } else { 0 })
    }

    fn elems(&self, seg: u16) -> Vec<u64> {
        self.instance.elem(usize::from(seg)).iter().map(WordSlot::get).collect()
    }

    /// Runs one GC instruction (see `j8bytecode::Op` for its fields).
    #[expect(clippy::too_many_lines, reason = "one arm per GC instruction")]
    pub fn run(mut self, op: Op, w: Insn) -> Result<(), WasmTrap> {
        let mc = self.store.mc;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        match op {
            Op::StructNew => {
                let id = self.ty(w.d());
                let layout = self.layout(id);
                let obj = WasmObject::alloc(mc, id, 1, &layout)?;
                if let Some(o) = WasmObject::get(obj) {
                    let mut r = b;
                    for &f in &layout.fields {
                        o.write(mc, f, 0, &layout, self.get(r, f));
                        r += Self::width(f);
                    }
                }
                self.set_word(b, obj);
            }
            Op::StructNewDefault => {
                let id = self.ty(u16::try_from(w.imm32()).unwrap_or(u16::MAX));
                let layout = self.layout(id);
                let obj = WasmObject::alloc(mc, id, 1, &layout)?;
                self.set_word(d, obj);
            }
            Op::StructGet | Op::StructGetS | Op::StructGetU => {
                let o = Self::object(self.word(a), WasmTrap::NullStructure)?;
                let layout = &*self.layout(o.head);
                let f = layout.fields[b];
                let (s, v) = o.read(f, 0, layout);
                self.set(d, f, (Self::unpack(f, s, op == Op::StructGetS), v));
            }
            Op::StructSet => {
                let o = Self::object(self.word(a), WasmTrap::NullStructure)?;
                let layout = &*self.layout(o.head);
                let f = layout.fields[b];
                o.write(mc, f, 0, layout, self.get(d, f));
            }
            Op::ArrayNew => {
                let (id, f) = self.array(w.d());
                let v = self.get(b, f);
                let n = Slot(self.word(b + Self::width(f))).u32();
                self.store.ctx.work(n as usize);
                let layout = self.layout(id);
                let obj = WasmObject::alloc(mc, id, n, &layout)?;
                if let Some(o) = WasmObject::get(obj) {
                    for i in 0..n {
                        o.write(mc, f, i, &layout, v);
                    }
                }
                self.set_word(b, obj);
            }
            Op::ArrayNewDefault => {
                let (id, _) = self.array(w.b());
                let n = Slot(self.word(a)).u32();
                self.store.ctx.work(n as usize);
                let layout = self.layout(id);
                let obj = WasmObject::alloc(mc, id, n, &layout)?;
                self.set_word(d, obj);
            }
            Op::ArrayNewFixed => {
                let (id, f) = self.array(w.d());
                let n = u32::from(w.a());
                self.store.ctx.work(n as usize);
                let layout = self.layout(id);
                let obj = WasmObject::alloc(mc, id, n, &layout)?;
                if let Some(o) = WasmObject::get(obj) {
                    let mut r = b;
                    for i in 0..n {
                        o.write(mc, f, i, &layout, self.get(r, f));
                        r += Self::width(f);
                    }
                }
                self.set_word(b, obj);
            }
            Op::ArrayNewData | Op::ArrayNewElem => {
                let (id, f) = self.array(w.d());
                let (s, n) = (Slot(self.word(b)).u32(), Slot(self.word(b + 1)).u32());
                let layout = self.layout(id);
                let items: Vec<(u64, u128)> = if op == Op::ArrayNewData {
                    let bytes = self.instance.data(usize::from(w.a()));
                    let size = f.bytes();
                    let (start, end) = (s as usize, (s as usize).checked_add((n as usize).checked_mul(size).ok_or(WasmTrap::OutOfBoundsMemory)?).ok_or(WasmTrap::OutOfBoundsMemory)?);
                    let chunk = bytes.get(start..end).ok_or(WasmTrap::OutOfBoundsMemory)?;
                    chunk.chunks(size).map(|c| Self::element(f, c)).collect()
                } else {
                    let items = self.elems(w.a());
                    let end = s.checked_add(n).ok_or(WasmTrap::OutOfBoundsTable)?;
                    items.get(s as usize..end as usize).ok_or(WasmTrap::OutOfBoundsTable)?.iter().map(|&w| (w, 0)).collect()
                };
                self.store.ctx.work(n as usize);
                let obj = WasmObject::alloc(mc, id, n, &layout)?;
                if let Some(o) = WasmObject::get(obj) {
                    for (i, &v) in (0..n).zip(&items) {
                        o.write(mc, f, i, &layout, v);
                    }
                }
                self.set_word(b, obj);
            }
            Op::ArrayGet | Op::ArrayGetS | Op::ArrayGetU => {
                let o = Self::object(self.word(a), WasmTrap::NullArray)?;
                let i = Self::range(o.len, self.word(b), 1)?.0;
                let layout = &*self.layout(o.head);
                let f = layout.fields[0];
                let (s, v) = o.read(f, i, layout);
                self.set(d, f, (Self::unpack(f, s, op == Op::ArrayGetS), v));
            }
            Op::ArraySet => {
                let o = Self::object(self.word(a), WasmTrap::NullArray)?;
                let i = Self::range(o.len, self.word(b), 1)?.0;
                let layout = &*self.layout(o.head);
                let f = layout.fields[0];
                o.write(mc, f, i, layout, self.get(d, f));
            }
            Op::ArrayLen => {
                let o = Self::object(self.word(a), WasmTrap::NullArray)?;
                self.set_word(d, u64::from(o.len));
            }
            Op::ArrayFill => {
                let o = Self::object(self.word(b), WasmTrap::NullArray)?;
                let layout = &*self.layout(o.head);
                let f = layout.fields[0];
                let v = self.get(b + 2, f);
                let (at, n) = Self::range(o.len, self.word(b + 1), self.word(b + 2 + Self::width(f)))?;
                self.store.ctx.work(n as usize);
                for i in at..at + n {
                    o.write(mc, f, i, layout, v);
                }
            }
            Op::ArrayCopy => {
                let dst = Self::object(self.word(b), WasmTrap::NullArray)?;
                let src = Self::object(self.word(b + 2), WasmTrap::NullArray)?;
                let n = self.word(b + 4);
                let (da, n) = Self::range(dst.len, self.word(b + 1), n)?;
                let (sa, _) = Self::range(src.len, self.word(b + 3), u64::from(n))?;
                self.store.ctx.work(n as usize);
                let layout = &*self.layout(src.head);
                let f = layout.fields[0];
                let items: Vec<(u64, u128)> = (sa..sa + n).map(|i| src.read(f, i, layout)).collect();
                let layout = &*self.layout(dst.head);
                for (i, v) in (da..da + n).zip(items) {
                    dst.write(mc, layout.fields[0], i, layout, v);
                }
            }
            Op::ArrayInitData | Op::ArrayInitElem => {
                let o = Self::object(self.word(b), WasmTrap::NullArray)?;
                let (da, s, n) = (self.word(b + 1), Slot(self.word(b + 2)).u32(), self.word(b + 3));
                let (da, n) = Self::range(o.len, da, n)?;
                self.store.ctx.work(n as usize);
                let layout = self.layout(o.head);
                let f = layout.fields[0];
                let items: Vec<(u64, u128)> = if op == Op::ArrayInitData {
                    let bytes = self.instance.data(usize::from(w.d()));
                    let size = f.bytes();
                    let end = (s as usize).checked_add(n as usize * size).ok_or(WasmTrap::OutOfBoundsMemory)?;
                    bytes.get(s as usize..end).ok_or(WasmTrap::OutOfBoundsMemory)?.chunks(size).map(|c| Self::element(f, c)).collect()
                } else {
                    let items = self.elems(w.d());
                    let end = s.checked_add(n).ok_or(WasmTrap::OutOfBoundsTable)?;
                    items.get(s as usize..end as usize).ok_or(WasmTrap::OutOfBoundsTable)?.iter().map(|&w| (w, 0)).collect()
                };
                for (i, v) in (da..da + n).zip(items) {
                    o.write(mc, f, i, &layout, v);
                }
            }
            Op::RefTest | Op::RefTestNull | Op::RefCast | Op::RefCastNull => {
                let r = self.ref_type(w.b()).ok_or(WasmTrap::Unsupported)?;
                let v = self.word(a);
                let ok = self.store.test(self.instance, v, r);
                if matches!(op, Op::RefTest | Op::RefTestNull) {
                    self.set_word(d, u64::from(ok));
                } else if ok {
                    self.set_word(d, v);
                } else {
                    return Err(WasmTrap::CastFailure);
                }
            }
            Op::AnyConvertExtern | Op::ExternConvertAny => {
                let v = self.word(a);
                self.set_word(d, v);
            }
            Op::RefI31 => {
                let v = Slot(self.word(a)).u32().cast_signed();
                self.set_word(d, u64::from(Word::I31(v)));
            }
            Op::I31GetS | Op::I31GetU => {
                let Word::I31(v) = Word::decode(self.word(a), Hierarchy::Any) else { return Err(WasmTrap::NullI31) };
                let v = if op == Op::I31GetS { u64::from(v.cast_unsigned()) } else { u64::from(v.cast_unsigned()) & I31_MASK };
                self.set_word(d, v);
            }
            _ => return Err(WasmTrap::Unsupported),
        }
        Ok(())
    }
}
