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

    /// A private field: only its name finds it, which no script has, and nothing that goes over the properties of an object says that it is there.
    const HIDDEN: u8 = 1 << 3;

    /// Those of a private field, which stays as it is in a frozen object too.
    pub(crate) const PRIVATE: Self = Self(Self::WRITABLE | Self::CONFIGURABLE | Self::HIDDEN);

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

    fn hidden(self) -> bool {
        self.0 & Self::HIDDEN != 0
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

/// With the shape that it leads to, if that is still there, and the key of it.
type Transition<'scope> = (SmallStr, Attrs, Weak<'scope, ShapeBrand>, ShapeKey);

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

    /// Of the names at the places `all`, which `key` gives.
    fn of<'k>(all: impl ExactSizeIterator<Item = usize>, key: impl Fn(usize) -> &'k str) -> Self {
        let mut index = Self(hashbrown::HashTable::with_capacity(all.len()));
        for i in all {
            index.push(i, &key);
        }
        index
    }

    /// Adds name `i`, which is not there yet.
    fn push<'k>(&mut self, i: usize, key: impl Fn(usize) -> &'k str) {
        let at = u32::try_from(i).expect("fewer than 2^32 properties");
        self.0.insert_unique(Self::hash(key(i)), at, |&at| Self::hash(key(at as usize)));
    }

    /// Forgets name `i`, which is `key`. The others stay where they are.
    fn remove(&mut self, i: usize, key: &str) {
        if let Ok(entry) = self.0.find_entry(Self::hash(key), |&at| at as usize == i) {
            entry.remove();
        }
    }

    fn find<'k>(&self, name: &Name<'_>, key: impl Fn(usize) -> &'k str) -> Option<usize> {
        self.0.find(name.hash(), |&at| key(at as usize) == name.text).map(|&at| at as usize)
    }
}

/// A name that is looked for in one object after the other: its hash is made once, if one of them asks for it.
pub(crate) struct Name<'k> {
    text: &'k str,
    hash: core::cell::OnceCell<u64>,
}

impl<'k> Name<'k> {
    #[inline]
    pub(crate) const fn new(text: &'k str) -> Self {
        Self { text, hash: core::cell::OnceCell::new() }
    }

    fn hash(&self) -> u64 {
        *self.hash.get_or_init(|| Index::hash(self.text))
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
    /// See [`Shape::DIGITS`] and [`Shape::FIXED`].
    traits: u32,
    /// The [`Shape::id`] of the shape without keys that this comes from, or [`Shape::NOBODY`]; 0 if it comes from none.
    root: usize,
}

std::thread_local! {
    /// The numbers of names, and whether an instruction that writes asked for them.
    static MARKS: core::cell::RefCell<hashbrown::HashMap<SmallStr, (u16, bool)>> = core::cell::RefCell::new(hashbrown::HashMap::new());
}

/// What a shape says of each of its properties for machine code to look at: the number of its name, if that is known to be always a value that may be replaced,
/// all objects with the shape are plain ones, and what is not in the object itself is in one piece; else 0. Objects of many shapes often have a property at the
/// same place, as when their classes have a base class that makes it. The numbers stay the same for the thread, which is where the shapes stay too.
pub struct ShapeMarks;

impl ShapeMarks {
    /// Where in a shape is how many properties it has, in 32 bits, and where the mark of the first one is, if it has one. Each has 16.
    pub const LEN: usize = core::mem::offset_of!(Shape<'static>, len);
    pub const FIRST: usize = core::mem::size_of::<Shape<'static>>();
    pub const SIZE: usize = core::mem::size_of::<u16>();
    /// For so many properties there is always a mark, which is 0 where a shape has fewer: nobody need ask then how many it has.
    pub const ALWAYS: usize = 24;

    /// Whether property `slot` of `shape` is always a value that may be replaced: never an accessor or one that is made only when somebody asks for it.
    pub fn always_data(shape: &Shape<'_>, slot: usize) -> bool {
        shape.attrs(slot).writable() && !crate::Lazy::possible(shape.key(slot))
    }

    /// The number of the name `text`, and whether it is asked for the first time, by an instruction that `writes` or by any. None if there are too many, or
    /// shapes are for several threads.
    pub(crate) fn number(text: &str, writes: bool) -> Option<(u16, bool)> {
        if cfg!(feature = "crossheap") {
            return None;
        }
        MARKS.with_borrow_mut(|all| {
            let next = u16::try_from(all.len() + 1).ok();
            if let Some((mark, written)) = all.get_mut(text) {
                let first = writes && !core::mem::replace(written, *written || writes);
                return Some((*mark, first));
            }
            all.insert(SmallStr::from(text), (next?, writes));
            Some((next?, true))
        })
    }

    /// Marks property `slot` of `shape`, if its name has a number and it is what that is to say.
    pub(crate) fn note(shape: &Shape<'_>, slot: usize) {
        if slot >= shape.len() || shape.marks()[slot].get() != 0 || shape.len() > INLINE + Store::WIDE || !shape.is_of_plain() || !Self::always_data(shape, slot) {
            return;
        }
        if let Some((mark, _)) = MARKS.with_borrow(|all| all.get(shape.key(slot)).copied()) {
            shape.marks()[slot].set(mark);
        }
    }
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

    /// How many bytes at the start of the tail the marks of `len` keys take, so that the ends come at a boundary of theirs.
    const fn marked(len: usize) -> usize {
        let len = if len < ShapeMarks::ALWAYS { ShapeMarks::ALWAYS } else { len };
        (ShapeMarks::SIZE * len).next_multiple_of(KEY_END)
    }

    /// See [`ShapeMarks`].
    fn marks(&self) -> &[IsoCell<u16>] {
        #[expect(clippy::cast_ptr_alignment, reason = "the tail starts at an 8-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.tail().cast(), self.len as usize)
        }
    }

    /// What of the tail comes after the marks: `len` ends, `len` attributes and `bytes` of text.
    fn table(&self) -> *const u8 {
        self.tail().wrapping_add(Self::marked(self.len as usize))
    }

    fn ends(&self) -> &[u32] {
        #[expect(clippy::cast_ptr_alignment, reason = "the marks end at a 4-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.table().cast::<u32>(), self.len as usize)
        }
    }

    fn attr_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.table().add(KEY_END * self.len as usize), self.len as usize) }
    }

    fn text(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.table().add((KEY_END + 1) * self.len as usize), self.bytes as usize) }
    }

    /// What [`Shape::root`] is for objects without a prototype. No shape is there.
    pub(crate) const NOBODY: usize = 1;

    fn build<'k>(mc: &Mutation<'scope>, root: usize, keys: impl Iterator<Item = (&'k str, Attrs)> + Clone) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = keys.clone().fold((0, 0), |(l, b), (k, _)| (l + 1, b + k.len()));
        let traits = keys.clone().fold(0, |all, (key, attrs)| all | Self::traits_of(key, attrs));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len), bytes: n(bytes), searches: IsoCell::new(0), traits, root };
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
        // With one more, the store may be in more than one piece.
        let marks: &[IsoCell<u16>] = if len < INLINE + Store::WIDE { self.marks() } else { &[] };
        let traits = self.traits | Self::traits_of(key, attrs);
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len + 1), bytes: end, searches: IsoCell::new(0), traits, root: self.root() };
        // SAFETY: see `table`.
        let ends = unsafe { core::slice::from_raw_parts(self.table(), KEY_END * len) };
        Self::alloc_marked(mc, s, marks, |t| {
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
        let traits = self.traits | if other.is_some_and(|(_, attrs)| !attrs.configurable()) { Self::FIXED } else { 0 };
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: self.len, bytes: self.bytes, searches: IsoCell::new(self.searches.get()), traits, root: 0 };
        // SAFETY: see `table`.
        let tail = unsafe { core::slice::from_raw_parts(self.table(), (KEY_END + 1) * len + self.bytes as usize) };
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
        Self::alloc_marked(mc, s, &[], fill)
    }

    /// As [`Self::alloc`]; the first keys have `marks`.
    fn alloc_marked(mc: &Mutation<'scope>, s: Self, marks: &[IsoCell<u16>], fill: impl FnOnce(&mut [core::mem::MaybeUninit<u8>])) -> ShapeRef<'scope> {
        let len = s.len();
        let tail = Self::marked(len) + (KEY_END + 1) * len + s.bytes as usize;
        let fill = |t: &mut [core::mem::MaybeUninit<u8>]| {
            let (all, rest) = t.split_at_mut(Self::marked(len));
            all.fill(core::mem::MaybeUninit::new(0));
            for (to, mark) in all.chunks_exact_mut(ShapeMarks::SIZE).zip(marks) {
                to.write_copy_of_slice(&mark.get().to_ne_bytes());
            }
            fill(rest);
        };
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
        self.traits & Self::DIGITS != 0
    }

    /// A key begins with a digit.
    const DIGITS: u32 = 1;
    /// A property may be one that is not configurable.
    const FIXED: u32 = 2;

    fn traits_of(key: &str, attrs: Attrs) -> u32 {
        let digit = key.as_bytes().first().is_some_and(u8::is_ascii_digit);
        (if digit { Self::DIGITS } else { 0 }) | if attrs.configurable() { 0 } else { Self::FIXED }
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
        self.find_name(&Name::new(key))
    }

    pub(crate) fn find_name(&self, key: &Name<'_>) -> Option<usize> {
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
            return side.index.get_or_init(|| Index::of(0..self.len(), |i| self.key(i))).find(key, |i| self.key(i));
        }
        self.keys().position(|(k, _)| k == key.text)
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

    /// The shapes that an object has had before it has this one, if each of its first properties was added to the one before. As long as these are kept,
    /// objects that are made in the same way have this shape too: else the first of them would go with the last object that is being made, and all that
    /// come after it would be others.
    pub fn before(&self) -> impl Iterator<Item = ShapeKey> {
        /// Those with more take too much memory, as each has all names.
        const MOST: usize = 32;
        let root = (self.root > Self::NOBODY && self.len() <= MOST).then(|| {
            // SAFETY: this shape keeps that one.
            unsafe { ShapeKey::from_id(self.root) }
        });
        core::iter::successors(root, |at| {
            // SAFETY: this shape keeps the first, and nothing is collected meanwhile.
            let at = unsafe { at.shape() };
            // The last one leads to this.
            if at.len() + 1 >= self.len() {
                return None;
            }
            let (key, attrs) = (self.key(at.len()), self.attrs(at.len()));
            let ts = at.side()?.transitions.borrow();
            let next = ts.find(transition_hash(key, attrs), |(k, a, ..)| *a == attrs && **k == *key)?;
            (!next.2.is_cleared()).then_some(next.3)
        })
    }

    /// The root for objects that have the prototype that this is the root for, and are no plain ones.
    pub(crate) fn unplain(&self, mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        self.next(mc, "", Self::UNPLAIN, || Self::empty(mc))
    }

    /// No property has these.
    const UNPLAIN: Attrs = Attrs(u8::MAX);

    /// The shape of an object that had this one when it was sealed or frozen, which is the same for all of them.
    fn closed(&self, mc: &Mutation<'scope>, frozen: bool) -> ShapeRef<'scope> {
        let kept = if frozen { Attrs::ENUMERABLE } else { Attrs::ENUMERABLE | Attrs::WRITABLE };
        let close = |attrs: Attrs| if attrs.hidden() { attrs } else { Attrs(attrs.0 & kept) };
        let keys = self.keys().map(|(key, attrs)| (key, close(attrs)));
        if self.keys().all(|(_, attrs)| close(attrs) == attrs) {
            return self.handle(mc);
        }
        self.next(mc, "", if frozen { Self::FROZEN } else { Self::SEALED }, || Self::build(mc, self.root, keys))
    }

    /// The shape of an object that was given properties with the same names by assignments, if it is known what they all start from.
    fn opened(&self, mc: &Mutation<'scope>) -> Option<ShapeRef<'scope>> {
        if self.root <= Self::NOBODY {
            return None;
        }
        // SAFETY: this shape keeps that one.
        let root = unsafe { ShapeKey::from_id(self.root).shape() };
        // Where the objects start from that lost or changed a property is a shape with all that they had then.
        if root.len() != 0 {
            return None;
        }
        Some(self.next(mc, "", Self::OPEN, || self.keys().fold(root.handle(mc), |to, (key, _)| to.child(mc, key, Attrs::PLAIN))))
    }

    /// Nor these.
    const FROZEN: Attrs = Attrs(u8::MAX - 1);
    const SEALED: Attrs = Attrs(u8::MAX - 2);
    const OPEN: Attrs = Attrs(u8::MAX - 3);

    fn next(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs, make: impl FnOnce() -> ShapeRef<'scope>) -> ShapeRef<'scope> {
        let mut ts = self.side_or_new(mc).transitions.borrow_mut();
        let hash = transition_hash(key, attrs);
        if let Ok(found) = ts.find_entry(hash, |(k, a, ..)| *a == attrs && **k == *key) {
            if let Some(child) = mc.upgrade(&found.get().2) {
                return child.get().handle(mc);
            }
            found.remove();
        }
        // Only grow when every slot is live. Churn can then reuse the existing capacity.
        if ts.len() == ts.capacity() {
            ts.retain(|(_, _, weak, _)| !weak.is_cleared());
            // Those that went leave marks, which would count as taken.
            ts.shrink_to_fit(|(k, a, ..)| transition_hash(k, *a));
        }
        let child = make();
        let next = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
        ts.insert_unique(hash, next, |(k, a, ..)| transition_hash(k, *a));
        child
    }
}

/// Names and values by place, in the order they came. What is removed leaves a hole, so that the others stay where they are: large objects are often
/// used as maps. Once more than half are holes, all moves together, in [`Self::remove`], or in [`Self::push`] when a small one gets
/// its index. Whoever calls these says that the object changed.
#[derive(Collect)]
pub struct Dict<'scope> {
    #[collect(require_static)]
    keys: Vec<Option<(SmallStr, Attrs)>>,
    #[collect(require_static)]
    index: Option<Index>,
    /// As in a [`Store`], and [`Self::hole`] for a hole.
    slots: Vec<ValueCell<'scope>>,
    holes: usize,
    /// A number that no other dictionary has had, for as long as every property stays at its place; 0 if nobody asked for it since. New
    /// properties change nothing about the places of the others.
    #[collect(require_static)]
    stamp: IsoCell<u64>,
    /// How often a property was read by its place, up to a point.
    #[collect(require_static)]
    reads: IsoCell<u32>,
    /// Somebody may know the address of a slot, until [`crate::values::places::changed`] is called.
    #[collect(require_static)]
    known: IsoCell<bool>,
}

/// The last [`Dict::stamp`].
static STAMPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl<'scope> Dict<'scope> {
    /// What says to whoever has its address that nothing is to be learned from the slot: it is no value of a property.
    fn hole() -> Value<'scope> {
        // SAFETY: nothing but bits.
        unsafe { Value::from_bits(crate::ValueBits::NOTHING) }
    }

    fn new(mc: &Mutation<'scope>, all: impl Iterator<Item = (SmallStr, Attrs, Slot<'scope>)>) -> Self {
        let (keys, slots) = all.map(|(k, a, s)| (Some((k, a)), ValueCell::new(s.encode(mc)))).unzip();
        let mut d = Self { keys, index: None, slots, holes: 0, stamp: IsoCell::new(0), reads: IsoCell::new(0), known: IsoCell::new(false) };
        d.reindex();
        d
    }

    fn slot(&self, i: usize) -> Slot<'scope> {
        Slot::decode(self.slots[i].get())
    }

    /// The slots are about to be elsewhere, or for other names.
    fn moves(&self) {
        if self.known.get() {
            self.known.set(false);
            crate::values::changed();
        }
    }

    fn stamp(&self) -> u64 {
        if self.stamp.get() == 0 {
            self.stamp.set(STAMPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1);
        }
        self.stamp.get()
    }

    /// The name at place `i`, which is no hole.
    fn name(keys: &[Option<(SmallStr, Attrs)>], i: usize) -> &str {
        &keys[i].as_ref().expect("a property's place").0
    }

    fn attrs(&self, i: usize) -> Attrs {
        self.keys[i].as_ref().expect("a property's place").1
    }

    fn property(&self, i: usize) -> Property<'scope> {
        Property::from((self.slot(i), self.attrs(i)))
    }

    fn len(&self) -> usize {
        self.keys.len() - self.holes
    }

    fn all(&self) -> impl Iterator<Item = (&SmallStr, Attrs, Slot<'scope>)> {
        self.keys.iter().zip(&self.slots).filter_map(|(k, s)| k.as_ref().map(|(k, a)| (k, *a, Slot::decode(s.get()))))
    }

    /// There are no holes.
    fn reindex(&mut self) {
        self.index = (self.keys.len() > LINEAR).then(|| Index::of(0..self.keys.len(), |i| Self::name(&self.keys, i)));
    }

    fn find(&self, key: &str) -> Option<usize> {
        self.find_name(&Name::new(key))
    }

    fn find_name(&self, key: &Name<'_>) -> Option<usize> {
        match &self.index {
            Some(m) => m.find(key, |i| Self::name(&self.keys, i)),
            None => self.keys.iter().position(|k| k.as_ref().is_some_and(|(k, _)| **k == *key.text)),
        }
    }

    fn push(&mut self, mc: &Mutation<'scope>, key: &str, attrs: Attrs, slot: Slot<'scope>) {
        if self.slots.len() == self.slots.capacity() {
            self.moves();
        }
        self.keys.push(Some((SmallStr::from(key), attrs)));
        self.slots.push(ValueCell::new(slot.encode(mc)));
        match &mut self.index {
            Some(m) => m.push(self.keys.len() - 1, |i| Self::name(&self.keys, i)),
            None if self.keys.len() > LINEAR => self.close(),
            None => {}
        }
    }

    /// Takes the holes out.
    fn close(&mut self) {
        if self.holes > 0 {
            self.stamp.set(0);
            self.moves();
            let mut keys = self.keys.iter();
            self.slots.retain(|_| keys.next().is_some_and(Option::is_some));
            self.keys.retain(Option::is_some);
            self.holes = 0;
        }
        self.reindex();
    }

    fn remove(&mut self, mc: &Mutation<'scope>, i: usize) {
        let Some((key, _)) = self.keys[i].take() else { return };
        self.stamp.set(0);
        if let Some(index) = &mut self.index {
            index.remove(i, &key);
        }
        self.slots[i].set(mc, Self::hole());
        self.holes += 1;
        // Another name would come to the same place.
        while !self.known.get() && self.keys.last().is_some_and(Option::is_none) {
            self.keys.pop();
            self.slots.pop();
            self.holes -= 1;
        }
        if self.holes > LINEAR && self.holes * 2 > self.keys.len() {
            self.close();
        }
    }
}

#[repr(C)]
#[cfg_attr(all(target_os = "linux", feature = "crossheap"), derive(paragc::Shared))]
pub struct Props<'scope> {
    // The order matters: with what comes before it in an object, all is in the first 64 bytes.
    shape: HandleSlot<'scope, Shape<'scope>>,
    inline: [ValueCell<'scope>; INLINE],
    /// What has no room inline, or the dictionary: see [`Self::DICT`].
    store: GcSlot<'scope, Erased>,
}

impl Default for Props<'_> {
    fn default() -> Self {
        Self { shape: HandleSlot::default(), store: GcSlot::default(), inline: core::array::from_fn(|_| ValueCell::new(Value::Undefined)) }
    }
}

unsafe impl crate::Trace for Props<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.shape.trace(t);
        self.store.trace(t);
        self.inline.iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.shape.relocate(t);
        self.store.relocate(t);
        self.inline.iter_mut().for_each(|c| c.relocate(t));
    }
}

impl<'scope> Props<'scope> {
    pub(crate) const SHAPE_OFFSET: usize = core::mem::offset_of!(Props<'static>, shape);
    pub(crate) const STORE_OFFSET: usize = core::mem::offset_of!(Props<'static>, store);
    pub(crate) const INLINE_OFFSET: usize = core::mem::offset_of!(Props<'static>, inline);
    pub const INLINE: usize = INLINE;
    /// Without a shape, what the first inline cell holds if the properties are in a dictionary, which is then in the place of the store. It is nobody's value.
    pub const DICT: u64 = crate::ValueBits::boxed(crate::ValueTag::LAZY, crate::ValueBits::PAYLOAD);

    /// With room for `n` properties, but in one piece: machine code takes the store of an object for that if its shape has no more than fit there.
    pub fn with_capacity(mc: &Mutation<'scope>, n: usize) -> Self {
        let store = (n > INLINE).then(|| Store::reserve_wide(mc, (n - INLINE).min(Store::WIDE)).gc());
        Self { store: GcSlot::from(store), ..Self::default() }
    }

    fn dict_cell(&self) -> Option<&'scope GcCell<'scope, Dict<'scope>>> {
        // SAFETY: that is what is there, see `with_dict`.
        let of = |all: ScopeLocal<'scope, Erased>| unsafe { ScopeLocal::<GcCell<'scope, Dict<'scope>>>::from_raw(all.as_ptr().cast()) };
        if self.is_dict() { self.store.get().map(|all| of(all).get()) } else { None }
    }

    fn store(&self) -> Option<Store<'scope>> {
        if self.is_dict() { None } else { self.store.get().map(|g| unsafe { Store::from_gc(g) }) }
    }

    /// Where the store is, without a look at it.
    pub(crate) fn store_address(&self) -> Option<*const u8> {
        self.store.get().map(|store| ScopeLocal::as_ptr(store).cast())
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
        self.shape.get().is_none() && self.inline[0].get().bits() == Self::DICT
    }

    pub fn len(&self) -> usize {
        match self.dict_cell() {
            Some(d) => d.borrow().len(),
            None => self.shape_ref().map_or(0, Shape::len),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All places of properties are below this. In a dictionary there may be more of them than properties: only [`Self::position`] tells which are in use.
    pub(crate) fn places(&self) -> usize {
        match self.dict_cell() {
            Some(d) => d.borrow().keys.len(),
            None => self.len(),
        }
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        match self.dict_cell() {
            Some(d) => d.borrow().find(key),
            None => self.shape_ref()?.find(key),
        }
    }

    pub fn key(&self, i: usize) -> SmallStr {
        match self.dict_cell() {
            Some(d) => SmallStr::from(Dict::name(&d.borrow().keys, i)),
            None => SmallStr::from(self.shape_ref().expect("a property's shape").key(i)),
        }
    }

    /// If the properties are in a dictionary, a number for it: as long as that is the same, a property stays at its [`Self::position`]. Whoever has the
    /// same number later has the same dictionary, whatever was collected or moved meanwhile.
    #[inline]
    pub fn dict_stamp(&self) -> Option<u64> {
        self.dict_cell().map(|d| d.borrow().stamp())
    }

    /// What the dictionary with the number `stamp` has at `place`, which a name had there under that number. None if this is another one, or if it is no
    /// larger than `most` and was read so often in this way that a shape is worth its price.
    #[inline]
    pub fn dict_slot(&self, stamp: u64, place: usize, most: usize) -> Option<Slot<'scope>> {
        let d = self.dict_cell()?.borrow();
        let reads = d.reads.get();
        if d.stamp.get() != stamp || reads as usize > d.keys.len() && d.keys.len() <= most {
            return None;
        }
        d.reads.set(reads.saturating_add(1));
        d.slots.get(place).map(|cell| Slot::decode(cell.get()))
    }

    /// The address of the dictionary, which stands for the shape, and that of the cell of [`Self::dict_slot`], for as long as nothing
    /// [changes](crate::Places::changes). What is in the cell may become something else than a value.
    pub fn dict_place(&self, stamp: u64, place: usize) -> Option<(usize, *const ValueCell<'scope>)> {
        let d = self.dict_cell()?.borrow();
        if d.stamp.get() != stamp {
            return None;
        }
        let cell = core::ptr::from_ref(d.slots.get(place)?);
        d.known.set(true);
        Some((self.store_address()?.addr(), cell))
    }

    /// Counts a read of the dictionary that had to look for the name. Whether there were more than it has properties.
    pub fn dict_read(&self) -> bool {
        self.dict_cell().is_some_and(|d| {
            let d = d.borrow();
            d.reads.set(d.reads.get().saturating_add(1));
            d.reads.get() as usize > d.keys.len()
        })
    }

    pub fn attrs(&self, i: usize) -> Attrs {
        match self.dict_cell() {
            Some(d) => d.borrow().attrs(i),
            None => self.shape_ref().expect("a property's shape").attrs(i),
        }
    }

    #[inline]
    pub fn read_data(&self, i: usize) -> Option<Value<'scope>> {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let v = self.cell(i)?.get();
        v.is_plain_slot().then_some(v)
    }

    /// As [`Self::read_data`], if that takes no search through a tree.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn read_near(&self, i: usize) -> Option<Value<'scope>> {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let v = match i.checked_sub(INLINE) {
            None => self.inline[i].get(),
            Some(k) => self.store()?.leaf_get(k)?,
        };
        v.is_plain_slot().then_some(v)
    }

    #[inline]
    pub fn write_data(&self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let Some(c) = self.cell(i) else { return false };
        if c.get().as_accessor().is_some() {
            return false;
        }
        c.set(mc, v);
        true
    }

    /// As [`Self::write_data`], if that takes no search through a tree.
    #[expect(clippy::inline_always, reason = "see `Self::read_near`")]
    #[inline(always)]
    pub fn write_near(&self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let cell = match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store().and_then(|store| store.near_cell(k)),
        };
        let Some(cell) = cell.filter(|cell| cell.get().is_plain_slot()) else { return false };
        cell.set(mc, v);
        true
    }

    #[inline]
    pub fn word(&self, i: usize) -> Option<Value<'scope>> {
        if self.is_dict() {
            return None;
        }
        Some(self.cell(i).map_or(Value::Undefined, ValueCell::get))
    }

    #[inline]
    pub fn same_words(&self, slots: &[(u16, Value<'scope>)]) -> bool {
        if self.is_dict() {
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
            Some(d) => d.borrow().slot(i),
            None => Slot::decode(self.cell(i).map_or(Value::Undefined, ValueCell::get)),
        }
    }

    pub fn get(&self, i: usize) -> Property<'scope> {
        if let Some(d) = self.dict_cell() {
            return d.borrow().property(i);
        }
        Property::from((self.slot(i), self.attrs(i)))
    }

    pub fn lookup(&self, key: &str) -> Option<(usize, Property<'scope>)> {
        self.lookup_name(&Name::new(key))
    }

    pub(crate) fn lookup_name(&self, key: &Name<'_>) -> Option<(usize, Property<'scope>)> {
        match self.dict_cell() {
            Some(d) => {
                let d = d.borrow();
                d.find_name(key).map(|i| (i, d.property(i)))
            }
            None => self.shape_ref()?.find_name(key).map(|i| (i, self.get(i))),
        }
    }

    #[inline]
    pub fn set_slot(&self, mc: &Mutation<'scope>, i: usize, slot: Slot<'scope>) {
        match self.dict_cell() {
            Some(d) => d.borrow_mut(mc).slots[i].set(mc, slot.encode(mc)),
            None => {
                if let Some(c) = self.cell(i) {
                    c.set(mc, slot.encode(mc));
                }
            }
        }
    }

    /// Goes over the keys, in the order they were added, but for those of private fields.
    pub fn each_key(&self, mut each: impl FnMut(&str, Attrs)) {
        self.each_place(|_, k, a| each(k, a));
    }

    /// As [`Self::each_key`], with the number of each property. Those of private fields are left out.
    pub fn each_place(&self, mut each: impl FnMut(usize, &str, Attrs)) {
        let mut at = 0;
        let mut each = |k: &str, a: Attrs| {
            if !a.hidden() {
                each(at, k, a);
            }
            at += 1;
        };
        match self.dict_cell() {
            Some(d) => d.borrow().all().for_each(|(k, a, _)| each(k, a)),
            None => self.shape_ref().into_iter().flat_map(Shape::keys).for_each(|(k, a)| each(k, a)),
        }
    }

    /// The shape that assignments of all these properties make, if they are enumerable data, and no more than other objects keep a shape for.
    pub(crate) fn assigned_shape(&self, mc: &Mutation<'scope>) -> Option<ShapeRef<'scope>> {
        let shape = self.shape()?;
        let all = shape.get().get();
        if all.len() > MAX_FAST || all.attr_bytes().iter().any(|&a| !Attrs(a).enumerable()) || (0..all.len()).any(|i| self.read_data(i).is_none()) {
            return None;
        }
        if all.attr_bytes().iter().all(|&a| a == Attrs::PLAIN.0) {
            return Some(shape);
        }
        // Whoever gets it has as many values as there are properties here: with more names, machine code would read past them.
        all.opened(mc).filter(|to| to.get().get().len() == all.len())
    }

    /// Seals or freezes all properties, unless this is a dictionary.
    pub(crate) fn close(&self, mc: &Mutation<'scope>, frozen: bool) -> bool {
        if let Some(shape) = self.shape_ref() {
            self.shape.set(Some(shape.closed(mc, frozen)));
        }
        !self.is_dict()
    }

    /// Whether all properties are known to be configurable without a look at each of them.
    #[inline]
    pub(crate) fn is_open(&self) -> bool {
        match self.shape_ref() {
            Some(shape) => shape.traits & Shape::FIXED == 0,
            None => !self.is_dict(),
        }
    }

    /// Whether all properties are sealed, or frozen.
    pub(crate) fn is_closed(&self, frozen: bool) -> bool {
        let closed = |attrs: Attrs| attrs.hidden() || !attrs.configurable() && !(frozen && attrs.writable());
        match self.dict_cell() {
            Some(d) => d.borrow().all().all(|(_, attrs, _)| closed(attrs)),
            None => self.shape_ref().is_none_or(|s| s.attr_bytes().iter().all(|&a| closed(Attrs(a)))),
        }
    }

    /// Whether any property is enumerable.
    pub fn any_enumerable(&self) -> bool {
        match self.dict_cell() {
            Some(d) => d.borrow().all().any(|(_, a, _)| a.enumerable()),
            None => self.shape_ref().is_some_and(|s| s.attr_bytes().iter().any(|&a| Attrs(a).enumerable())),
        }
    }

    /// All properties but private fields.
    pub fn entries(&self) -> Vec<(SmallStr, Property<'scope>)> {
        self.all().into_iter().filter(|(_, a, _)| !a.hidden()).map(|(k, a, s)| (k, Property::from((s, a)))).collect()
    }

    fn with_dict(&self, mc: &Mutation<'scope>, f: impl FnOnce(&mut Dict<'scope>)) {
        if !self.is_dict() {
            let d = mc.alloc(GcCell::new(mc, Dict::new(mc, self.all().into_iter())));
            self.shape.set(None);
            // Once in dictionary mode, only the dictionary should root property values.
            // SAFETY: it is an object of the heap, whatever kind of one.
            self.store.set(mc.gc_scope(), Some(unsafe { ScopeLocal::from_raw(d.as_ptr().cast()) }));
            for cell in &self.inline {
                cell.set(mc, Value::Undefined);
            }
            // SAFETY: nothing but bits.
            self.inline[0].set(mc, unsafe { Value::from_bits(Self::DICT) });
        }
        f(&mut self.dict_cell().expect("just converted").borrow_mut(mc));
    }

    /// The store with room for cell `i`, if it is in one piece and not that of a dictionary, for machine code to put a new property there.
    pub(crate) fn make_room(&self, mc: &Mutation<'scope>, i: usize) -> Option<*const u8> {
        if self.is_dict() {
            return None;
        }
        let store = Store::with_room(self.store(), mc, i)?;
        self.store.set(mc.gc_scope(), Some(store.gc()));
        self.store_address()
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
        self.push_as(mc, key, prop.slot, Attrs::from(&prop), wide, root);
    }

    pub(crate) fn push_as(&self, mc: &Mutation<'scope>, key: &str, slot: Slot<'scope>, attrs: Attrs, wide: bool, root: impl Fn() -> Root<'scope>) {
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
            if self.advance(mc, from, to, slot) {
                return;
            }
        }
        self.with_dict(mc, |d| d.push(mc, key, attrs, slot));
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

    /// As [`Self::push_to`], if there is a shape already and room for property `i`, the new one.
    #[expect(clippy::inline_always, reason = "see `Self::read_near`")]
    #[inline(always)]
    pub fn push_near(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, i: usize, v: Value<'scope>) -> bool {
        if self.shape.get().is_none() {
            return false;
        }
        debug_assert!(to.len() == i + 1 && self.len() == i, "one more property");
        let cell = match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store().and_then(|store| store.near_cell(k)),
        };
        let Some(cell) = cell else { return false };
        cell.set(mc, v);
        self.shape.set(Some(to));
        true
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        debug_assert!(self.shape_ref().is_none() && !self.is_dict());
        let mut filled = 0;
        for (i, slot) in slots.into_iter().enumerate().take(to.len()) {
            let v = slot.encode(mc);
            filled += 1;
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
        debug_assert_eq!(filled, to.len(), "each name of a shape needs its value");
        self.shape.set(Some(to));
    }

    /// Whether to give the object a shape of its own rather than a dictionary when a property is removed or gets other
    /// attributes: a script's globals are read through caches, which only know shapes. It costs what a dictionary's
    /// removal does, which makes its index again.
    fn reshapes(&self, wide: bool) -> bool {
        wide && !self.is_dict() && self.len() <= MAX_WIDE
    }

    /// The object holds just `props`, under a shape no other object has: what was cached for the old one is not found again.
    /// `root` is the [`Shape::root`] of what else is like it, or 0.
    fn reshape(&self, mc: &Mutation<'scope>, root: usize, props: impl Iterator<Item = (SmallStr, Attrs, Slot<'scope>)>) {
        let (keys, slots): (Vec<_>, Vec<_>) = props.map(|(k, a, s)| ((k, a), s)).unzip();
        let to = Shape::rooted(mc, root, &keys);
        self.shape.set(None);
        let store = (slots.len() > INLINE).then(|| Store::reserve_wide(mc, slots.len() - INLINE).gc());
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

    /// Turns a dictionary back into a shape, unless it is a very large one. `root` is as for [`Self::reshape`].
    pub(crate) fn settle(&self, mc: &Mutation<'scope>, root: usize) {
        if self.is_dict() && self.len() <= MAX_WIDE {
            let all = self.all();
            self.reshape(mc, root, all.into_iter());
        }
    }

    fn all(&self) -> Vec<(SmallStr, Attrs, Slot<'scope>)> {
        match self.dict_cell() {
            Some(d) => d.borrow().all().map(|(k, a, s)| (k.clone(), a, s)).collect(),
            None => (0..self.len()).map(|i| (self.key(i), self.attrs(i), self.slot(i))).collect(),
        }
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
            d.keys[i].as_mut().expect("a property's place").1 = attrs;
            d.slots[i].set(mc, prop.slot.encode(mc));
        });
    }

    pub fn remove(&self, mc: &Mutation<'scope>, i: usize, wide: bool) {
        if self.reshapes(wide) {
            let mut all = self.all();
            all.remove(i);
            return self.reshape(mc, 0, all.into_iter());
        }
        self.with_dict(mc, |d| d.remove(mc, i));
    }

    pub fn retain(&self, mc: &Mutation<'scope>, keep: impl Fn(&str) -> bool) {
        if self.all().iter().all(|(k, ..)| keep(k)) {
            return;
        }
        self.with_dict(mc, |d| {
            for key in &mut d.keys {
                if key.as_ref().is_some_and(|(k, _)| !keep(k)) {
                    *key = None;
                    d.stamp.set(0);
                    d.holes += 1;
                }
            }
            d.close();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Attrs, Shape, ShapeBrand, ShapeKey};
    use crate::{Heap, Mutation};
    use core::num::NonZeroUsize;

    /// The shapes that adding three names gives, one after another.
    fn path<'scope>(mc: &Mutation<'scope>, root: &Shape<'scope>) -> [usize; 3] {
        let mut at = root.handle(mc);
        ["a", "b", "c"].map(|key| {
            at = at.get().get().child(mc, key, Attrs(0));
            at.id()
        })
    }

    #[test]
    fn shapes_kept_with_those_before_are_found_again() {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            let (root, kept, ids) = heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                let root = Shape::empty(&mc);
                let ids = path(&mc, root.get().get());
                // SAFETY: as above.
                let last = unsafe { ShapeKey::from_id(ids[2]).handle() };
                let before: alloc::vec::Vec<_> = last.get().get().before().collect();
                assert_eq!(before.iter().map(|k| k.id()).collect::<alloc::vec::Vec<_>>(), [root.id(), ids[0], ids[1]]);
                // SAFETY: as above.
                let kept = before.iter().map(|k| mc.stash::<ShapeBrand>(unsafe { k.handle() }.get())).chain([mc.stash::<ShapeBrand>(last.get())]).collect::<alloc::vec::Vec<_>>();
                (mc.stash::<ShapeBrand>(root.get()), kept, ids)
            });
            heap.collect();
            heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 1) };
                assert_eq!(path(&mc, mc.fetch(&root).get()), ids);
            });
            drop(kept);
        });
    }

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
