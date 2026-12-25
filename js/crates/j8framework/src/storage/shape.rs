use alloc::vec::Vec;
use core::hash::{BuildHasher, BuildHasherDefault};
use core::num::NonZeroUsize;

use crate::{Handle, HandleSlot, Weak};
use j8lockfree::{AtomicRefCell, OnceBox};

use crate::Collect;
use rustc_hash::FxHasher;

use crate::Store;
use crate::{Erased, GcCell, GcSlot, IsoCell, Mutation, Property, ScopeLocal, Slot, SmallStr, Value, ValueCell};

const LINEAR: usize = 8;

const INDEX_AFTER: u32 = 4;

const MAX_FAST: usize = 256;

/// The most properties of a wide object (`Object::widen`) that a removed or redefined one leaves fast.
const MAX_WIDE: usize = 8192;

const INLINE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attrs(u8);

impl Attrs {
    const ENUMERABLE: u8 = 1;
    const WRITABLE: u8 = 1 << 1;
    const CONFIGURABLE: u8 = 1 << 2;

    /// Those of a property that an assignment makes.
    pub(crate) const PLAIN: Self = Self(Self::ENUMERABLE | Self::WRITABLE | Self::CONFIGURABLE);

    pub fn enumerable(self) -> bool {
        self.0 & Self::ENUMERABLE != 0
    }

    pub fn writable(self) -> bool {
        self.0 & Self::WRITABLE != 0
    }

    pub fn configurable(self) -> bool {
        self.0 & Self::CONFIGURABLE != 0
    }
}

impl From<&Property<'_>> for Attrs {
    /// An accessor is never writable here, so that a writable property of a shape is data.
    fn from(p: &Property<'_>) -> Self {
        let writable = p.writable && matches!(p.slot, Slot::Data(_));
        Self((u8::from(p.enumerable) * Self::ENUMERABLE) | (u8::from(writable) * Self::WRITABLE) | (u8::from(p.configurable) * Self::CONFIGURABLE))
    }
}

impl<'scope> From<(Slot<'scope>, Attrs)> for Property<'scope> {
    fn from((slot, a): (Slot<'scope>, Attrs)) -> Self {
        Self { slot, enumerable: a.enumerable(), writable: a.writable(), configurable: a.configurable() }
    }
}

pub type ShapeRef<'scope> = Handle<'scope, Shape<'scope>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ShapeKey(NonZeroUsize);

impl ShapeKey {
    #[inline]
    pub fn id(self) -> usize {
        self.0.get()
    }

    /// The key of the shape with this [`ShapeKey::id`].
    ///
    /// # Safety
    /// There is one.
    #[inline]
    pub unsafe fn from_id(id: usize) -> Self {
        // SAFETY: an id is the address of a handle.
        Self(unsafe { NonZeroUsize::new_unchecked(id) })
    }

    pub unsafe fn shape<'a>(self) -> &'a Shape<'a> {
        unsafe { Handle::<'a, Shape<'a>>::from_id(self.id()) }.get().get()
    }

    pub unsafe fn handle<'scope>(self) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.id()) }
    }
}

unsafe impl crate::Trace for ShapeKey {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        unsafe { self.handle() }.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.trace(t);
    }
}

impl From<ShapeRef<'_>> for ShapeKey {
    fn from(h: ShapeRef<'_>) -> Self {
        // SAFETY: the shape has this id.
        unsafe { Self::from_id(h.id()) }
    }
}

paragc::brand!(pub ShapeBrand = for<'heap, 'scope> Shape<'scope>);

type Transition<'scope> = (SmallStr, Attrs, Weak<'scope, ShapeBrand>);

/// Where to look for a transition. Objects that start empty can go on with thousands of keys.
fn transition_hash(key: &str, attrs: Attrs) -> u64 {
    BuildHasherDefault::<FxHasher>::default().hash_one((key, attrs.0))
}

/// Finds names among many: where each is in the list that has them.
#[derive(Clone, Default)]
struct Index(hashbrown::HashTable<u32>);

impl Index {
    fn hash(key: &str) -> u64 {
        BuildHasherDefault::<FxHasher>::default().hash_one(key)
    }

    /// Of the `len` names that `key` gives.
    fn of<'k>(len: usize, key: impl Fn(usize) -> &'k str) -> Self {
        let mut index = Self(hashbrown::HashTable::with_capacity(len));
        for i in 0..len {
            index.push(i, &key);
        }
        index
    }

    /// Adds name `i`, which is not there yet.
    fn push<'k>(&mut self, i: usize, key: impl Fn(usize) -> &'k str) {
        let at = u32::try_from(i).expect("fewer than 2^32 properties");
        self.0.insert_unique(Self::hash(key(i)), at, |&i| Self::hash(key(i as usize)));
    }

    fn find<'k>(&self, name: &str, key: impl Fn(usize) -> &'k str) -> Option<usize> {
        self.0.find(Self::hash(name), |&i| key(i as usize) == name).map(|&i| i as usize)
    }
}

pub struct ShapeSide<'scope> {
    transitions: AtomicRefCell<hashbrown::HashTable<Transition<'scope>>>,
    index: OnceBox<Index>,
    /// The prototype that the shape is the root for. Whoever has an object of a shape that comes from it has that too: nobody else is to keep it.
    proto: OnceBox<Weak<'scope, crate::ObjectBrand>>,
}

unsafe impl crate::Trace for ShapeSide<'_> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut crate::Tracer<'_>) {}
}

#[repr(C)]
pub struct Shape<'scope> {
    this: IsoCell<usize>,
    side: GcSlot<'scope, ShapeSide<'scope>>,
    len: u32,
    bytes: u32,
    searches: IsoCell<u32>,
    digit_keys: u32,
    /// The [`Shape::id`] of the shape without keys that this comes from, or [`Shape::NOBODY`]; 0 if it comes from none.
    root: usize,
}

/// Where the first property of an object starts from: all objects of a shape are plain ones with the same prototype, or none is a plain one.
pub enum Root<'scope> {
    /// The shape that the prototype has for that.
    Of(ShapeRef<'scope>),
    /// There is no prototype.
    Nobody,
    /// No other object is to have the shape.
    Alone,
}

const _: () = assert!(core::mem::size_of::<Shape<'static>>().is_multiple_of(8), "the key table starts right after the shape");

unsafe impl crate::Trace for Shape<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.side.trace(t);
        if self.root > Self::NOBODY {
            // SAFETY: this shape kept that one until now.
            unsafe { ShapeKey::from_id(self.root) }.trace(t);
        }
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.side.relocate(t);
        if self.root > Self::NOBODY {
            // SAFETY: as above.
            unsafe { ShapeKey::from_id(self.root) }.trace(t);
        }
    }
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl paragc::Shared for Shape<'_> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        <GcSlot<'_, ShapeSide<'_>> as paragc::Shared>::edges(map, at + paragc::EdgeMap::offset(core::mem::offset_of!(Shape<'static>, side)));
    }
}

const KEY_END: usize = core::mem::size_of::<u32>();

impl<'scope> Shape<'scope> {
    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    fn ends(&self) -> &[u32] {
        #[expect(clippy::cast_ptr_alignment, reason = "the tail starts at an 8-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.tail().cast::<u32>(), self.len as usize)
        }
    }

    fn attr_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.tail().add(KEY_END * self.len as usize), self.len as usize) }
    }

    fn text(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.tail().add((KEY_END + 1) * self.len as usize), self.bytes as usize) }
    }

    /// What [`Shape::root`] is for objects without a prototype. No shape is there.
    pub(crate) const NOBODY: usize = 1;

    fn build<'k>(mc: &Mutation<'scope>, root: usize, keys: impl Iterator<Item = (&'k str, Attrs)> + Clone) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = keys.clone().fold((0, 0), |(l, b), (k, _)| (l + 1, b + k.len()));
        let digit_keys = keys.clone().any(|(k, _)| k.as_bytes().first().is_some_and(u8::is_ascii_digit));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len), bytes: n(bytes), searches: IsoCell::new(0), digit_keys: u32::from(digit_keys), root };
        let fill = |t: &mut [core::mem::MaybeUninit<u8>]| {
            let (ends, rest) = t.split_at_mut(KEY_END * len);
            let (attrs, text) = rest.split_at_mut(len);
            let mut end = 0;
            for (i, (k, a)) in keys.enumerate() {
                text[end..end + k.len()].iter_mut().zip(k.as_bytes()).for_each(|(d, &b)| _ = d.write(b));
                end += k.len();
                ends[KEY_END * i..KEY_END * (i + 1)].iter_mut().zip(n(end).to_ne_bytes()).for_each(|(d, b)| _ = d.write(b));
                attrs[i].write(a.0);
            }
        };
        Self::alloc(mc, s, fill)
    }

    /// The shape with one more key: what a program that builds objects makes the most of, so the keys before it are copied as a whole.
    fn extend(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = (self.len(), self.bytes as usize);
        let end = n(bytes + key.len());
        let digit_keys = self.digit_keys | u32::from(key.as_bytes().first().is_some_and(u8::is_ascii_digit));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len + 1), bytes: end, searches: IsoCell::new(0), digit_keys, root: self.root() };
        // SAFETY: the tail is `len` ends, `len` attributes and `bytes` of text, see `ends`.
        let ends = unsafe { core::slice::from_raw_parts(self.tail(), KEY_END * len) };
        Self::alloc(mc, s, |t| {
            let mut at = 0;
            for part in [ends, &end.to_ne_bytes(), self.attr_bytes(), &[attrs.0], self.text(), key.as_bytes()] {
                t[at..at + part.len()].write_copy_of_slice(part);
                at += part.len();
            }
        })
    }

    /// A shape of its own with the same keys, of which the one at `i` has `attrs`. A program may change those of each global, one after another.
    fn with_attrs(&self, mc: &Mutation<'scope>, i: usize, attrs: Attrs) -> ShapeRef<'scope> {
        self.alone(mc, Some((i, attrs)))
    }

    /// A shape with the same keys that no object has yet, and maybe other attributes of one.
    fn alone(&self, mc: &Mutation<'scope>, other: Option<(usize, Attrs)>) -> ShapeRef<'scope> {
        let len = self.len();
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: self.len, bytes: self.bytes, searches: IsoCell::new(self.searches.get()), digit_keys: self.digit_keys, root: 0 };
        // SAFETY: the tail is `len` ends, `len` attributes and `bytes` of text, see `ends`.
        let tail = unsafe { core::slice::from_raw_parts(self.tail(), (KEY_END + 1) * len + self.bytes as usize) };
        let new = Self::alloc(mc, s, |t| {
            t.write_copy_of_slice(tail);
            if let Some((i, attrs)) = other {
                t[KEY_END * len + i].write(attrs.0);
            }
        });
        if let Some(index) = self.side().and_then(|s| s.index.get()) {
            new.get().side_or_new(mc).index.get_or_init(|| index.clone());
        }
        new
    }

    /// Allocates `s` with the key table `fill` writes.
    fn alloc(mc: &Mutation<'scope>, s: Self, fill: impl FnOnce(&mut [core::mem::MaybeUninit<u8>])) -> ShapeRef<'scope> {
        let len = s.len();
        let tail = (KEY_END + 1) * len + s.bytes as usize;
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        let h = mc.gc_scope().alloc_shared_handle_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        let h = mc.gc_scope().alloc_handle_tail(s, tail, fill);
        h.this.set(h.id());
        if len > LINEAR {
            h.get().side_or_new(mc);
        }
        h
    }

    pub fn handle(&self, _: &Mutation<'scope>) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.this.get()) }
    }

    pub fn id(&self) -> usize {
        self.this.get()
    }

    pub fn digit_keys(&self) -> bool {
        self.digit_keys != 0
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn keys(&self) -> impl Iterator<Item = (&str, Attrs)> + Clone + '_ {
        (0..self.len()).map(|i| (self.key(i), self.attrs(i)))
    }

    fn side(&self) -> Option<&ShapeSide<'scope>> {
        self.side.get().map(ScopeLocal::get)
    }

    fn side_or_new(&self, mc: &Mutation<'scope>) -> &ShapeSide<'scope> {
        if let Some(s) = self.side() {
            return s;
        }
        let s = mc.alloc(ShapeSide { transitions: AtomicRefCell::new(hashbrown::HashTable::new()), index: OnceBox::default(), proto: OnceBox::default() });
        self.side.set(mc.gc_scope(), Some(s));
        ScopeLocal::get(s)
    }

    pub fn find(&self, key: &str) -> Option<usize> {
        if let Some(m) = self.side().and_then(|s| s.index.get()) {
            return m.find(key, |i| self.key(i));
        }
        if self.len() > LINEAR
            && let Some(side) = self.side()
            && {
                let n = self.searches.get();
                self.searches.set(n.saturating_add(1));
                n >= INDEX_AFTER
            }
        {
            return side.index.get_or_init(|| Index::of(self.len(), |i| self.key(i))).find(key, |i| self.key(i));
        }
        self.keys().position(|(k, _)| k == key)
    }

    pub fn key(&self, i: usize) -> &str {
        let ends = self.ends();
        let start = if i == 0 { 0 } else { ends[i - 1] as usize };
        unsafe { core::str::from_utf8_unchecked(&self.text()[start..ends[i] as usize]) }
    }

    pub fn attrs(&self, i: usize) -> Attrs {
        Attrs(self.attr_bytes()[i])
    }

    /// The shape without keys that this comes from, see [`Root`].
    #[inline]
    pub fn root(&self) -> usize {
        if self.root == 0 { self.id() } else { self.root }
    }

    fn rooted(mc: &Mutation<'scope>, root: usize, keys: &[(SmallStr, Attrs)]) -> ShapeRef<'scope> {
        Self::build(mc, root, keys.iter().map(|(k, a)| (&**k, *a)))
    }

    /// The root for the objects that `proto` is the prototype of.
    pub(crate) fn root_of(mc: &Mutation<'scope>, proto: crate::JsObject<'scope>) -> ShapeRef<'scope> {
        let root = Self::empty(mc);
        root.get().get().side_or_new(mc).proto.get_or_init(|| mc.weak::<crate::ObjectBrand>(proto));
        root
    }

    /// The prototype that all objects of this shape have, if they have one. None if that is not known here, or there are no such objects any more.
    pub fn proto(&self, mc: &Mutation<'scope>) -> Option<Option<crate::JsObject<'scope>>> {
        if self.root() == Self::NOBODY {
            return Some(None);
        }
        self.origin()?.proto.get().and_then(|proto| mc.upgrade(proto)).map(Some)
    }

    /// Whether objects of this shape are plain ones with the same prototype, or with none.
    pub fn is_of_plain(&self) -> bool {
        self.root() == Self::NOBODY || self.has_proto()
    }

    /// Whether objects of this shape are plain ones with the same prototype.
    pub fn has_proto(&self) -> bool {
        self.origin().is_some_and(|side| side.proto.get().is_some())
    }

    /// What there is of the root.
    fn origin(&self) -> Option<&ShapeSide<'scope>> {
        if self.root == Self::NOBODY {
            return None;
        }
        if self.root > Self::NOBODY {
            // SAFETY: this shape keeps that one.
            return unsafe { ShapeKey::from_id(self.root).shape() }.side();
        }
        self.side()
    }

    fn empty(mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        Self::build(mc, 0, core::iter::empty())
    }

    pub fn child(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs) -> ShapeRef<'scope> {
        self.next(mc, key, attrs, || self.extend(mc, key, attrs))
    }

    /// The root for objects that have the prototype that this is the root for, and are no plain ones.
    pub(crate) fn unplain(&self, mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        self.next(mc, "", Self::UNPLAIN, || Self::empty(mc))
    }

    /// No property has these.
    const UNPLAIN: Attrs = Attrs(u8::MAX);

    fn next(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs, make: impl FnOnce() -> ShapeRef<'scope>) -> ShapeRef<'scope> {
        let mut ts = self.side_or_new(mc).transitions.borrow_mut();
        let hash = transition_hash(key, attrs);
        if let Ok(found) = ts.find_entry(hash, |(k, a, _)| *a == attrs && **k == *key) {
            if let Some(child) = mc.upgrade(&found.get().2) {
                return child.get().handle(mc);
            }
            found.remove();
        }
        // Only grow when every slot is live. Churn can then reuse the existing capacity.
        if ts.len() == ts.capacity() {
            ts.retain(|(_, _, weak)| !weak.is_cleared());
            // Those that went leave marks, which would count as taken.
            ts.shrink_to_fit(|(k, a, _)| transition_hash(k, *a));
        }
        let child = make();
        let next = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()));
        ts.insert_unique(hash, next, |(k, a, _)| transition_hash(k, *a));
        child
    }
}

#[derive(Collect)]
pub struct Dict<'scope> {
    #[collect(require_static)]
    keys: Vec<(SmallStr, Attrs)>,
    #[collect(require_static)]
    index: Option<Index>,
    slots: Vec<Slot<'scope>>,
}

impl Dict<'_> {
    fn reindex(&mut self) {
        self.index = (self.keys.len() > LINEAR).then(|| Index::of(self.keys.len(), |i| &self.keys[i].0));
    }

    fn find(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(m) => m.find(key, |i| &self.keys[i].0),
            None => self.keys.iter().position(|(k, _)| **k == *key),
        }
    }
}

#[repr(C)]
#[cfg_attr(all(target_os = "linux", feature = "crossheap"), derive(paragc::Shared))]
pub struct Props<'scope> {
    // The order matters: with what comes before it in an object, all but the dictionary, which few have, is in the first 64 bytes.
    shape: HandleSlot<'scope, Shape<'scope>>,
    inline: [ValueCell<'scope>; INLINE],
    store: GcSlot<'scope, Erased>,
    dict: GcSlot<'scope, GcCell<'scope, Dict<'scope>>>,
}

impl Default for Props<'_> {
    fn default() -> Self {
        Self { shape: HandleSlot::default(), store: GcSlot::default(), dict: GcSlot::default(), inline: core::array::from_fn(|_| ValueCell::new(Value::Undefined)) }
    }
}

unsafe impl crate::Trace for Props<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.shape.trace(t);
        self.store.trace(t);
        self.dict.trace(t);
        self.inline.iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.shape.relocate(t);
        self.store.relocate(t);
        self.dict.relocate(t);
        self.inline.iter_mut().for_each(|c| c.relocate(t));
    }
}

impl<'scope> Props<'scope> {
    pub(crate) const SHAPE_OFFSET: usize = core::mem::offset_of!(Props<'static>, shape);
    pub(crate) const STORE_OFFSET: usize = core::mem::offset_of!(Props<'static>, store);
    pub(crate) const DICT_OFFSET: usize = core::mem::offset_of!(Props<'static>, dict);
    pub(crate) const INLINE_OFFSET: usize = core::mem::offset_of!(Props<'static>, inline);
    pub const INLINE: usize = INLINE;

    /// With room for `n` properties, but in one piece: machine code takes the store of an object for that if its shape has no more than fit there.
    pub fn with_capacity(mc: &Mutation<'scope>, n: usize) -> Self {
        let store = (n > INLINE).then(|| Store::reserve(mc, (n - INLINE).min(Store::LEAF)).gc());
        Self { store: GcSlot::from(store), ..Self::default() }
    }

    fn dict_cell(&self) -> Option<&'scope GcCell<'scope, Dict<'scope>>> {
        self.dict.get().map(ScopeLocal::get)
    }

    fn store(&self) -> Option<Store<'scope>> {
        self.store.get().map(|g| unsafe { Store::from_gc(g) })
    }

    /// The store, if there is one: None if that is more than one piece.
    #[expect(clippy::option_option, reason = "nothing, one or many")]
    pub(crate) fn leaf(&self) -> Option<Option<ScopeLocal<'scope, Erased>>> {
        self.store().map_or(Some(None), |store| store.is_leaf().then(|| Some(store.gc())))
    }

    /// What is in the place of property `i`, be it a value or not.
    pub(crate) fn raw(&self, i: usize) -> Option<Value<'scope>> {
        self.cell(i).map(ValueCell::get)
    }

    pub fn store_path(&self, i: usize) -> Option<crate::StorePath> {
        self.store()?.path(i.checked_sub(INLINE)?)
    }

    #[inline]
    fn cell(&self, i: usize) -> Option<&ValueCell<'scope>> {
        match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store()?.cell(k),
        }
    }

    /// Where the value of property `i` is, if this has a shape or no properties: there it stays until the shape is another or a collection moves it.
    pub fn place(&self, i: usize) -> Option<*const ValueCell<'scope>> {
        if self.is_dict() { None } else { self.cell(i).map(core::ptr::from_ref) }
    }

    #[inline]
    pub(crate) fn shape_handle(&self) -> Option<ShapeRef<'scope>> {
        self.shape.get()
    }

    #[inline]
    pub(crate) fn shape_ref(&self) -> Option<&'scope Shape<'scope>> {
        self.shape.get().map(|h| h.get().get())
    }

    #[inline]
    pub fn shape_id(&self) -> Option<usize> {
        self.shape.get().map(Handle::id)
    }

    #[inline]
    pub fn shape(&self) -> Option<ShapeRef<'scope>> {
        self.shape.get()
    }

    #[inline]
    pub fn is_dict(&self) -> bool {
        self.dict.get().is_some()
    }

    pub fn len(&self) -> usize {
        match self.dict_cell() {
            Some(d) => d.borrow().keys.len(),
            None => self.shape_ref().map_or(0, Shape::len),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        match self.dict_cell() {
            Some(d) => d.borrow().find(key),
            None => self.shape_ref()?.find(key),
        }
    }

    pub fn key(&self, i: usize) -> SmallStr {
        match self.dict_cell() {
            Some(d) => d.borrow().keys[i].0.clone(),
            None => SmallStr::from(self.shape_ref().expect("a property's shape").key(i)),
        }
    }

    pub fn attrs(&self, i: usize) -> Attrs {
        match self.dict_cell() {
            Some(d) => d.borrow().keys[i].1,
            None => self.shape_ref().expect("a property's shape").attrs(i),
        }
    }

    #[inline]
    pub fn read_data(&self, i: usize) -> Option<Value<'scope>> {
        let v = self.cell(i)?.get();
        v.is_plain_slot().then_some(v)
    }

    #[inline]
    pub fn write_data(&self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        let Some(c) = self.cell(i) else { return false };
        if c.get().as_accessor().is_some() {
            return false;
        }
        c.set(mc, v);
        true
    }

    #[inline]
    pub fn word(&self, i: usize) -> Option<Value<'scope>> {
        if self.dict.get().is_some() {
            return None;
        }
        Some(self.cell(i).map_or(Value::Undefined, ValueCell::get))
    }

    #[inline]
    pub fn same_words(&self, slots: &[(u16, Value<'scope>)]) -> bool {
        if self.dict.get().is_some() {
            return false;
        }
        let mut store = None;
        let mut loaded = false;
        for &(i, orig) in slots {
            let got = match usize::from(i).checked_sub(INLINE) {
                None => self.inline[usize::from(i)].get(),
                Some(k) => {
                    if !loaded {
                        store = self.store();
                        loaded = true;
                    }
                    let Some(cell) = store.and_then(|s| s.cell(k)) else { return false };
                    cell.get()
                }
            };
            if got.bits() != orig.bits() {
                return false;
            }
        }
        true
    }

    #[inline]
    pub fn slot(&self, i: usize) -> Slot<'scope> {
        match self.dict_cell() {
            Some(d) => d.borrow().slots[i],
            None => Slot::decode(self.cell(i).map_or(Value::Undefined, ValueCell::get)),
        }
    }

    pub fn get(&self, i: usize) -> Property<'scope> {
        if let Some(d) = self.dict_cell() {
            let d = d.borrow();
            return Property::from((d.slots[i], d.keys[i].1));
        }
        Property::from((self.slot(i), self.attrs(i)))
    }

    pub fn lookup(&self, key: &str) -> Option<(usize, Property<'scope>)> {
        match self.dict_cell() {
            Some(d) => {
                let d = d.borrow();
                d.find(key).map(|i| (i, Property::from((d.slots[i], d.keys[i].1))))
            }
            None => self.shape_ref()?.find(key).map(|i| (i, self.get(i))),
        }
    }

    #[inline]
    pub fn set_slot(&self, mc: &Mutation<'scope>, i: usize, slot: Slot<'scope>) {
        match self.dict_cell() {
            Some(d) => d.borrow_mut(mc).slots[i] = slot,
            None => {
                if let Some(c) = self.cell(i) {
                    c.set(mc, slot.encode(mc));
                }
            }
        }
    }

    /// Goes over the keys, in the order they were added.
    pub fn each_key(&self, mut each: impl FnMut(&str, Attrs)) {
        match self.dict_cell() {
            Some(d) => d.borrow().keys.iter().for_each(|(k, a)| each(k, *a)),
            None => self.shape_ref().into_iter().flat_map(Shape::keys).for_each(|(k, a)| each(k, a)),
        }
    }

    /// The shape, if all properties are data that an assignment could have made, and there are no more than other objects keep a shape for.
    pub(crate) fn assigned_shape(&self) -> Option<ShapeRef<'scope>> {
        let shape = self.shape()?;
        let all = shape.get().get();
        (all.len() <= MAX_FAST && all.attr_bytes().iter().all(|&a| a == Attrs::PLAIN.0) && (0..all.len()).all(|i| self.read_data(i).is_some())).then_some(shape)
    }

    /// Whether any property is enumerable.
    pub fn any_enumerable(&self) -> bool {
        match self.dict_cell() {
            Some(d) => d.borrow().keys.iter().any(|(_, a)| a.enumerable()),
            None => self.shape_ref().is_some_and(|s| s.attr_bytes().iter().any(|&a| Attrs(a).enumerable())),
        }
    }

    pub fn entries(&self) -> Vec<(SmallStr, Property<'scope>)> {
        (0..self.len()).map(|i| (self.key(i), self.get(i))).collect()
    }

    fn to_dict(&self) -> Dict<'scope> {
        let shape = self.shape_ref();
        let n = shape.map_or(0, Shape::len);
        let mut d = Dict {
            keys: (0..n).map(|i| (SmallStr::from(shape.expect("a fast shape").key(i)), shape.expect("a fast shape").attrs(i))).collect(),
            index: None,
            slots: (0..n).map(|i| Slot::decode(self.cell(i).map_or(Value::Undefined, ValueCell::get))).collect(),
        };
        d.reindex();
        d
    }

    fn with_dict(&self, mc: &Mutation<'scope>, f: impl FnOnce(&mut Dict<'scope>)) {
        if self.dict.get().is_none() {
            let d = mc.alloc(GcCell::new(mc, self.to_dict()));
            self.dict.set(mc.gc_scope(), Some(d));
            self.shape.set(None);
            // Once in dictionary mode, only the dictionary should root property values.
            self.store.set(mc.gc_scope(), None);
            for cell in &self.inline {
                cell.set(mc, Value::Undefined);
            }
        }
        f(&mut self.dict_cell().expect("just converted").borrow_mut(mc));
    }

    fn advance(&self, mc: &Mutation<'scope>, from: Option<ShapeRef<'scope>>, to: ShapeRef<'scope>, slot: Slot<'scope>) -> bool {
        let n = to.len() - 1;
        let v = slot.encode(mc);
        match n.checked_sub(INLINE) {
            None => self.inline[n].set(mc, v),
            Some(k) => {
                let cur = self.store();
                let grown = Store::put(cur, mc, k, k, v);
                if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                    self.store.set(mc.gc_scope(), Some(grown.gc()));
                }
            }
        }
        if self.shape.get() != from {
            return false;
        }
        self.shape.set(Some(to));
        true
    }

    pub fn push(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>, wide: bool, root: impl Fn() -> Root<'scope>) {
        let attrs = Attrs::from(&prop);
        while !self.is_dict() {
            let from = self.shape();
            let to = match from {
                Some(f) if !wide && f.len() >= MAX_FAST => break,
                Some(f) => f.child(mc, key, attrs),
                None => match root() {
                    Root::Of(r) => r.child(mc, key, attrs),
                    Root::Nobody => Shape::rooted(mc, Shape::NOBODY, &[(SmallStr::from(key), attrs)]),
                    Root::Alone => Shape::rooted(mc, 0, &[(SmallStr::from(key), attrs)]),
                },
            };
            if self.advance(mc, from, to, prop.slot) {
                return;
            }
        }
        self.with_dict(mc, |d| {
            d.keys.push((SmallStr::from(key), attrs));
            d.slots.push(prop.slot);
            match &mut d.index {
                Some(m) => m.push(d.keys.len() - 1, |i| &d.keys[i].0),
                None => d.reindex(),
            }
        });
    }

    pub fn push_to(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slot: Slot<'scope>) {
        loop {
            let from = self.shape();
            debug_assert_eq!(to.len(), from.map_or(0, |f| f.len()) + 1);
            if self.advance(mc, from, to, slot) {
                return;
            }
        }
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        debug_assert!(self.shape_ref().is_none() && !self.is_dict());
        for (i, slot) in slots.into_iter().enumerate().take(to.len()) {
            let v = slot.encode(mc);
            match i.checked_sub(INLINE) {
                None => self.inline[i].set(mc, v),
                Some(k) => {
                    let cur = self.store();
                    let grown = Store::put(cur, mc, k, k, v);
                    if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                        self.store.set(mc.gc_scope(), Some(grown.gc()));
                    }
                }
            }
        }
        self.shape.set(Some(to));
    }

    /// Whether to give the object a shape of its own rather than a dictionary when a property is removed or gets other
    /// attributes: a script's globals are read through caches, which only know shapes. It costs what a dictionary's
    /// removal does, which makes its index again.
    fn reshapes(&self, wide: bool) -> bool {
        wide && !self.is_dict() && self.len() <= MAX_WIDE
    }

    /// The object holds just `props`, under a shape no other object has: what was cached for the old one is not found again.
    fn reshape(&self, mc: &Mutation<'scope>, props: impl Iterator<Item = (SmallStr, Attrs, Slot<'scope>)>) {
        let (keys, slots): (Vec<_>, Vec<_>) = props.map(|(k, a, s)| ((k, a), s)).unzip();
        let to = Shape::rooted(mc, 0, &keys);
        self.shape.set(None);
        let store = (slots.len() > INLINE).then(|| Store::reserve(mc, slots.len() - INLINE).gc());
        self.store.set(mc.gc_scope(), store);
        for cell in &self.inline {
            cell.set(mc, Value::Undefined);
        }
        self.fill(mc, to, slots);
    }

    /// The object, which has no property yet, gets the shape that its first one starts from.
    pub(crate) fn begin(&self, root: ShapeRef<'scope>) {
        if self.shape.get().is_none() && !self.is_dict() {
            self.shape.set(Some(root));
        }
    }

    /// The object is not what others of its shape are any more: it has another prototype, whose root that is, or is no plain one.
    pub(crate) fn part(&self, mc: &Mutation<'scope>, root: &Root<'scope>) {
        let Some(shape) = self.shape_ref() else { return };
        let to = match root {
            Root::Of(root) if root.id() == shape.root() => return,
            Root::Of(root) if shape.len() <= MAX_FAST => shape.keys().fold(*root, |to, (key, attrs)| to.child(mc, key, attrs)),
            _ => shape.alone(mc, None),
        };
        self.shape.set(Some(to));
    }

    /// Turns a dictionary back into a shape, unless it is a very large one.
    pub(crate) fn settle(&self, mc: &Mutation<'scope>) {
        if self.is_dict() && self.len() <= MAX_WIDE {
            let all = self.all();
            self.dict.set(mc.gc_scope(), None);
            self.reshape(mc, all.into_iter());
        }
    }

    fn all(&self) -> Vec<(SmallStr, Attrs, Slot<'scope>)> {
        (0..self.len()).map(|i| (self.key(i), self.attrs(i), self.slot(i))).collect()
    }

    pub fn replace(&self, mc: &Mutation<'scope>, i: usize, prop: Property<'scope>, wide: bool) {
        let attrs = Attrs::from(&prop);
        if self.attrs(i) == attrs {
            return self.set_slot(mc, i, prop.slot);
        }
        if self.reshapes(wide)
            && let Some(from) = self.shape()
        {
            self.set_slot(mc, i, prop.slot);
            return self.shape.set(Some(from.get().with_attrs(mc, i, attrs)));
        }
        self.with_dict(mc, |d| {
            d.keys[i].1 = attrs;
            d.slots[i] = prop.slot;
        });
    }

    pub fn remove(&self, mc: &Mutation<'scope>, i: usize, wide: bool) {
        if self.reshapes(wide) {
            let mut all = self.all();
            all.remove(i);
            return self.reshape(mc, all.into_iter());
        }
        self.with_dict(mc, |d| {
            d.keys.remove(i);
            d.slots.remove(i);
            d.reindex();
        });
    }

    pub fn retain(&self, mc: &Mutation<'scope>, keep: impl Fn(&str) -> bool) {
        let gone: Vec<usize> = (0..self.len()).filter(|&i| !keep(&self.key(i))).collect();
        if gone.is_empty() {
            return;
        }
        self.with_dict(mc, |d| {
            for &i in gone.iter().rev() {
                d.keys.remove(i);
                d.slots.remove(i);
            }
            d.reindex();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Attrs, Shape, ShapeBrand};
    use crate::{Heap, Mutation};
    use core::num::NonZeroUsize;

    #[test]
    fn transitions_reuse_live_shapes_and_reclaim_dead_branches() {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            let (parent, held, capacity) = heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                let parent = Shape::empty(&mc);
                let shape = parent.get().get();
                let held = shape.child(&mc, "key", Attrs(0));
                assert_ne!(held.id(), shape.child(&mc, "key", Attrs(1)).id());
                for i in 0..32 {
                    shape.child(&mc, &alloc::format!("branch{i}"), Attrs(0));
                }
                let capacity = shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity();
                (mc.stash::<ShapeBrand>(parent.get()), mc.stash::<ShapeBrand>(held.get()), capacity)
            });
            for generation in 1..=4 {
                heap.collect();
                heap.scope(|m| {
                    let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), generation) };
                    let shape = mc.fetch(&parent).get();
                    assert_eq!(shape.child(&mc, "key", Attrs(0)).id(), mc.fetch(&held).get().id());
                    let replaced = shape.child(&mc, "key", Attrs(1));
                    assert_eq!(shape.child(&mc, "key", Attrs(1)).id(), replaced.id());
                    assert_eq!(replaced.get().get().attrs(0), Attrs(1));
                    for i in 0..32 {
                        shape.child(&mc, &alloc::format!("branch{generation}-{i}"), Attrs(0));
                    }
                    assert!(shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity() <= capacity);
                });
            }
        });
    }
}
