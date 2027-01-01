//! Where the properties are that instructions found in objects of many shapes, for machine code to reach them without a call.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU64, Ordering};
use std::thread::LocalKey;

use crate::{JsObject, Layout, ShapeMarks, Object, ShapeKey, Value, ValueBits, ValueCell, ValueKind, ValueTag};

std::thread_local! {
    /// Changes whenever objects may have moved or gone, and whenever a watched one (see [`Object::watch`]) gets other properties or another prototype.
    /// Every isolate stays on its thread, and what others do says nothing about its objects: with one number for all, each collection of a
    /// worker would empty the tables of the page.
    static CHANGES: Cell<u64> = const { Cell::new(1) };
    /// Changes whenever a global variable that [`globals`] is asked for may be elsewhere or something else than a value.
    static GLOBALS: Cell<u64> = const { Cell::new(1) };
    /// What is to be 0 when `CHANGES` changes. See [`Current`].
    static CURRENT: RefCell<Vec<*const Cell<usize>>> = const { RefCell::new(Vec::new()) };
    /// The tables that have something in them, which is to go when that changes.
    static SHARED: RefCell<Vec<*const Shared>> = const { RefCell::new(Vec::new()) };
}

/// Gives `number` a value that no thread's had before.
pub(crate) fn renumber(number: &'static LocalKey<Cell<u64>>) {
    static LAST: AtomicU64 = AtomicU64::new(1);
    number.set(LAST.fetch_add(1, Ordering::Relaxed) + 1);
}

/// See [`GLOBALS`].
pub(crate) fn globals_changed() {
    renumber(&GLOBALS);
}

/// The number that changes whenever an object that is watched with [`Object::watch_global`] gets, loses or changes a property in another way than by a
/// new value, and whenever objects may have moved. It is of this thread, for as long as that runs.
#[inline]
pub fn globals() -> *const u64 {
    GLOBALS.with(Cell::as_ptr).cast_const().cast()
}

/// See [`CHANGES`].
pub(crate) fn changed() {
    renumber(&CHANGES);
    CURRENT.with_borrow_mut(|all| {
        for word in all.drain(..) {
            // SAFETY: whoever put it there takes it away before it goes.
            unsafe { &*word }.set(0);
        }
    });
    SHARED.with_borrow_mut(|all| {
        for table in all.drain(..) {
            // SAFETY: a table takes itself away before it goes.
            unsafe { &*table }.empty();
        }
    });
}

/// Words that say whether what somebody found is still so: each is 1 until [`Places::changes`] changes, and 0 from then on. That is less to look at than
/// the number.
pub struct Current;

impl Current {
    /// Has `word` be 1 until something changes.
    ///
    /// # Safety
    /// It stays where it is until [`Self::forget`], and only this thread uses it.
    pub unsafe fn keep(word: &Cell<usize>) {
        if word.replace(1) == 0 {
            CURRENT.with_borrow_mut(|all| all.push(word));
        }
    }

    /// `word` is about to go.
    pub fn forget(word: &Cell<usize>) {
        if word.replace(0) != 0 {
            // At the end of the thread the list may be gone.
            let _ = CURRENT.try_with(|all| all.borrow_mut().retain(|&other| !core::ptr::eq(other, word)));
        }
    }
}

/// What there is instead of a property, if no object of all that were searched has one.
static NOTHING: u64 = ValueBits::UNDEFINED;
/// What there is by the tag of a function, see [`Places::keep_instance`]: whether objects are instances of it, as long as the word at `at` is `want`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Instance {
    is: u64,
    at: *const u64,
    want: u64,
}

// SAFETY: the shared ones are for a word that nobody changes.
unsafe impl Sync for Instance {}
// SAFETY: the others go with the table they are in, as do the objects that the words are in.
unsafe impl Send for Instance {}

impl Instance {
    pub const IS: usize = core::mem::offset_of!(Self, is);
    pub const AT: usize = core::mem::offset_of!(Self, at);
    pub const WANT: usize = core::mem::offset_of!(Self, want);
    /// So many are kept at a time for functions that may get another prototype.
    const KEPT: usize = 128;
    /// Those for functions that keep their prototype.
    const ALWAYS: [Self; 2] = [Self::always(ValueBits::FALSE), Self::always(ValueBits::TRUE)];

    const fn always(is: u64) -> Self {
        Self { is, at: &raw const NOTHING, want: ValueBits::UNDEFINED }
    }
}

static IS_INSTANCE: [Instance; 2] = Instance::ALWAYS;

/// A property that instructions found in objects of one shape, as long as [`Places::stamp`] is the same.
#[derive(Clone, Copy, Default)]
#[repr(C, align(32))]
struct Place {
    /// The shape of the objects, which they all have, or, of objects without a property, the prototype they all have, by address. The bits that no
    /// address has are those of the stamp.
    shape: u64,
    /// The name, or the instruction.
    tag: u64,
    /// If the property is not the object's own: the address of the cell with the value. Else the first bit is set, the next one if the cell is not in the
    /// object but in its store, then come [`Place::AT_BITS`] with how many bytes from the start of that it is, and, if the objects get the property there,
    /// the address of the prototype of the object.
    cell: u64,
    /// If the property is not the object's own: the prototype of the object, by address. If they get it: the shape that they have then, by address.
    /// Otherwise 0.
    with: u64,
}

impl Place {
    const ADDRESS_BITS: u32 = 48;
    const AT_BITS: u32 = 14;
    const OWN: u64 = 1 << 63;
    const IN_STORE: u64 = 1 << 62;

    /// What [`Place::cell`] is for property `slot` of an object itself, which has its store in one piece.
    fn own(slot: usize) -> u64 {
        let (at, or) = match slot.checked_sub(Layout::INLINE_PROPS) {
            None => (Layout::OBJECT_INLINE + slot * Layout::CELL, 0),
            Some(cell) => (Layout::STORE_CELLS + cell * Layout::CELL, Self::IN_STORE),
        };
        Self::OWN | or | (at as u64) << Self::ADDRESS_BITS
    }

    /// The property of the object itself that [`Place::cell`] is for.
    fn slot(self) -> usize {
        let at = (self.cell >> Self::ADDRESS_BITS) as usize & ((1 << Self::AT_BITS) - 1);
        if self.cell & Self::IN_STORE == 0 { (at - Layout::OBJECT_INLINE) / Layout::CELL } else { (at - Layout::STORE_CELLS) / Layout::CELL + Layout::INLINE_PROPS }
    }
}

const _: () = assert!(Layout::STORE_CELLS + Layout::PROPERTY_CELLS * Layout::CELL < 1 << Place::AT_BITS && Layout::OBJECT_INLINE + Layout::INLINE_PROPS * Layout::CELL < 1 << Place::AT_BITS);

/// What makes the loop over an array one over its elements, for machine code to see that by itself: arrays without symbols of their own whose
/// prototype is `proto` have the usual iterator, as long as `changes` is [`Places::changes`] and there is `next` in `cell`.
#[derive(Default)]
#[repr(C)]
pub struct Walk {
    proto: Cell<usize>,
    changes: Cell<u64>,
    cell: Cell<usize>,
    next: Cell<u64>,
    /// `changes` too, if besides nothing has a `return` to call when a loop is left early.
    quiet: Cell<u64>,
}

impl Walk {
    pub const PROTO: usize = core::mem::offset_of!(Self, proto);
    pub const CHANGES: usize = core::mem::offset_of!(Self, changes);
    pub const CELL: usize = core::mem::offset_of!(Self, cell);
    pub const NEXT: usize = core::mem::offset_of!(Self, next);
    pub const QUIET: usize = core::mem::offset_of!(Self, quiet);

    /// Notes that this is so now, with `steps`, the prototype of the iterators, whose `next` is the usual one.
    pub(crate) fn keep(&self, proto: JsObject<'_>, steps: JsObject<'_>) {
        let changes = CHANGES.get();
        if (self.proto.get(), self.changes.get()) == (proto.as_ptr().addr(), changes) {
            return;
        }
        let props = steps.get().props();
        let Some(cell) = props.position("next").and_then(|slot| props.place(slot)) else { return };
        proto.get().watch();
        steps.get().watch();
        self.proto.set(proto.as_ptr().addr());
        self.changes.set(changes);
        self.cell.set(cell.expose_provenance());
        // That was said of the arrays of another page.
        self.quiet.set(0);
        // SAFETY: it is a cell of the object.
        self.next.set(unsafe { &*cell }.get().bits());
    }

    /// Whether arrays with the prototype `proto` are taken apart without an iterator, as far as this knows.
    pub(crate) fn holds(&self, proto: JsObject<'_>) -> bool {
        let changes = CHANGES.get();
        // SAFETY: as nothing changed, the cell is one of the object that it was of.
        (self.proto.get(), self.changes.get(), self.quiet.get()) == (proto.as_ptr().addr(), changes, changes)
            && unsafe { &*core::ptr::with_exposed_provenance::<ValueCell<'_>>(self.cell.get()) }.get().bits() == self.next.get()
    }

    /// As [`Self::keep`], and that neither `steps` nor what it inherits from has a `return`.
    pub(crate) fn keep_quiet(&self, proto: JsObject<'_>, steps: JsObject<'_>) {
        self.keep(proto, steps);
        let changes = CHANGES.get();
        // What is kept may still be for another page, if this one's could not be.
        if (self.proto.get(), self.changes.get()) == (proto.as_ptr().addr(), changes) && self.quiet.get() != changes {
            core::iter::successors(Some(steps), |p| p.proto()).for_each(|p| p.get().watch());
            self.quiet.set(changes);
        }
    }
}

/// A property that instructions found in plain objects of one shape, which says what their prototype is.
#[derive(Clone, Copy, Default)]
#[repr(C, align(16))]
struct Common {
    /// The shape, or, of objects without a property, the prototype, by address, and above that the number of the name. 0 if there is nothing.
    key: u64,
    /// The address of the cell with the value if the property is not the object's own. Else the first bit is set, the next one if the cell is in the
    /// object's store, and the lower half says how many bytes from the start of the object or of that it is.
    at: u64,
}

/// Where [`Shared::search`] found a property.
enum Spot<'scope> {
    Own(usize),
    Above(JsObject<'scope>, usize),
    Nowhere,
}

impl Spot<'_> {
    /// What [`Common::at`] is for that in `o`, if it is a value.
    fn at(self, o: JsObject<'_>) -> Option<u64> {
        match self {
            Self::Own(slot) => {
                let props = o.get().props();
                props.read_data(slot)?;
                let Some(cell) = slot.checked_sub(Layout::INLINE_PROPS) else { return Some(Shared::OWN | (Layout::OBJECT_INLINE + slot * Layout::CELL) as u64) };
                // All objects of the shape have a store of one piece then, if they have one.
                let whole = props.len() <= Layout::INLINE_PROPS + Layout::PROPERTY_CELLS && matches!(props.leaf(), Some(Some(_)));
                whole.then_some(Shared::OWN | 1 << Shared::IN_STORE | (Layout::STORE_CELLS + cell * Layout::CELL) as u64)
            }
            Self::Above(holder, slot) => {
                let props = holder.get().props();
                props.read_data(slot)?;
                Some(props.place(slot)?.expose_provenance() as u64)
            }
            Self::Nowhere => Some((&raw const NOTHING).expose_provenance() as u64),
        }
    }
}

/// Properties of names in plain objects, for machine code to find with as little as possible. What is here holds, but the cells may have
/// something else than values. It is emptied whenever [`Places::changes`] changes.
#[repr(C)]
pub struct Shared {
    pairs: [[Cell<Common>; 2]; Self::SIZE],
    /// Which pairs have something.
    used: RefCell<Vec<u16>>,
}

impl Shared {
    /// How many pairs there are.
    const SIZE: usize = 1 << 13;
    /// The size of a pair, and of one of it.
    pub const PAIR: usize = size_of::<[Common; 2]>();
    pub const ONE: usize = size_of::<Common>();
    pub const KEY: usize = core::mem::offset_of!(Common, key);
    pub const AT: usize = core::mem::offset_of!(Common, at);
    /// Names with a greater number are never here.
    pub const NAMES: u32 = u16::MAX as u32;
    /// By how much the number of the name is shifted in [`Self::KEY`].
    pub const NAME_SHIFT: u32 = 48;
    /// Shapes are known by addresses so far from each other.
    const STEP: usize = size_of::<usize>();
    /// By how much to shift the address of a shape to have how far from the start its pair is, if [`Self::from`] is added and with [`Self::MASK`].
    pub const SHAPE_SHIFT: u32 = (Self::PAIR / Self::STEP).trailing_zeros();
    pub const MASK: usize = (Self::SIZE - 1) * Self::PAIR;
    /// Which bit of [`Self::AT`] says that the cell is in the object's store.
    pub const IN_STORE: u32 = 62;
    const OWN: u64 = 1 << 63;

    /// Shapes that are made together have numbers next to each other, as have names: the numbers of names are spread, so that those of one shape are
    /// not where the next shapes have others.
    pub const fn from(name: u32) -> usize {
        (name.wrapping_mul(0x9E37_79B1) >> 7) as usize * Self::PAIR & Self::MASK
    }

    #[inline]
    fn pair(&self, shape: usize, name: u32) -> usize {
        ((shape << Self::SHAPE_SHIFT).wrapping_add(Self::from(name)) & Self::MASK) / Self::PAIR
    }

    /// Sanderling: whether `(id, name)` is already cached in `self.pairs`, promoting a second-slot
    /// hit to the first slot without touching `self.used` (`b.key != 0` implies `a.key != 0`).
    #[inline]
    fn has(&self, id: usize, name: u32) -> bool {
        let want = id as u64 | u64::from(name) << Self::NAME_SHIFT;
        let [first, second] = &self.pairs[self.pair(id, name)];
        let a = first.get();
        if a.key == want {
            return true;
        }
        let b = second.get();
        if b.key == want {
            first.set(b);
            second.set(a);
            return true;
        }
        false
    }

    /// Finds property `text`, whose number is `name`, for `o` and all of its shape, if it is a value in `o`, or no object has it. Says whether it is here
    /// now.
    #[inline]
    pub fn look(&self, o: JsObject<'_>, name: u32, text: &str) -> bool {
        let Some(id) = Self::id(o, name) else { return false };
        // Sanderling: `Shared` is eagerly emptied by `changed()` on GC or watched prototype
        // mutation, so an existing `(id, name)` entry is guaranteed valid — skip re-walking the
        // prototype chain and re-probing shapes.
        if self.has(id, name) {
            return true;
        }
        self.look_miss(o, id, name, text)
    }

    fn look_miss(&self, o: JsObject<'_>, id: usize, name: u32, text: &str) -> bool {
        let Some(found) = Self::search(o, text) else { return false };
        let own = if let Spot::Own(slot) = found { Some(slot) } else { None };
        let Some(at) = found.at(o) else { return false };
        if let (Some(shape), Some(slot)) = (o.get().props().shape_ref(), own) {
            ShapeMarks::note(shape, slot);
        }
        self.keep(id, name, at);
        true
    }

    /// Sanderling: whether property `name` of dictionary `o` is already cached in `self.pairs`
    /// with a live (non-hole) slot cell, avoiding `dict_cell` and `used` borrows on hits.
    #[inline]
    pub fn has_in_dict(&self, o: JsObject<'_>, name: u32) -> bool {
        if name == 0 || name >= Self::NAMES {
            return false;
        }
        let d = o.get();
        let props = d.props();
        if !d.is_plain() || !props.is_dict() {
            return false;
        }
        let Some(dict) = props.store_address() else { return false };
        let dict = dict.addr();
        let want = dict as u64 | u64::from(name) << Self::NAME_SHIFT;
        let [first, second] = &self.pairs[self.pair(dict, name)];
        let a = first.get();
        if a.key == want {
            // SAFETY: `Shared` is emptied on GC and whenever a dictionary reallocates or compacts
            // (`Dict::moves`), so `a.at` points to a live `ValueCell` inside this dictionary's
            // `slots`. If the property was deleted and re-added elsewhere, the old slot holds
            // `ValueBits::NOTHING` (`Dict::hole()`) and must be refreshed.
            return unsafe { &*core::ptr::with_exposed_provenance::<ValueCell<'_>>(a.at as usize) }.get().bits() != ValueBits::NOTHING;
        }
        let b = second.get();
        if b.key == want {
            // SAFETY: as above.
            if unsafe { &*core::ptr::with_exposed_provenance::<ValueCell<'_>>(b.at as usize) }.get().bits() != ValueBits::NOTHING {
                first.set(b);
                second.set(a);
                return true;
            }
        }
        false
    }

    /// As [`Self::look`], for what `o` has at `place` in its dictionary with the number `stamp`: see [`crate::Props::dict_place`]. That address stands for
    /// the shape, which there is none of.
    #[inline]
    pub fn keep_in_dict(&self, o: JsObject<'_>, name: u32, stamp: u64, place: usize) {
        if name == 0 || name >= Self::NAMES || !o.get().is_plain() {
            return;
        }
        // Sanderling: skip `dict_cell` borrow and `used.borrow_mut()` if already cached live.
        if self.has_in_dict(o, name) {
            return;
        }
        self.keep_in_dict_miss(o, name, stamp, place);
    }

    fn keep_in_dict_miss(&self, o: JsObject<'_>, name: u32, stamp: u64, place: usize) {
        if let Some((dict, cell)) = o.get().props().dict_place(stamp, place) {
            self.keep(dict, name, cell.expose_provenance() as u64);
        }
    }

    /// As [`Self::look`], if an object above `o` has `getter` as property `text`, which returns property `inner` of the object and does nothing else:
    /// that is what is here for `text` then.
    pub fn look_given(&self, o: JsObject<'_>, name: u32, text: &str, getter: JsObject<'_>, inner: &str) -> bool {
        let Some(id) = Self::id(o, name) else { return false };
        // Sanderling: fast-path out when `(id, name)` is already cached.
        if self.has(id, name) {
            return true;
        }
        let Some(Spot::Above(holder, slot)) = Self::search(o, text) else { return false };
        if !matches!(holder.get().props().slot(slot), crate::Slot::Accessor { get: Some(get), .. } if get.as_ptr().addr() == getter.as_ptr().addr()) {
            return false;
        }
        let Some(at) = Self::search(o, inner).and_then(|found| found.at(o)) else { return false };
        self.keep(id, name, at);
        true
    }

    /// What `o` is known by here, if it can be.
    #[inline]
    fn id(o: JsObject<'_>, name: u32) -> Option<usize> {
        let d = o.get();
        if name == 0 || name >= Self::NAMES || d.props().is_dict() || !d.is_plain() {
            return None;
        }
        match (d.props().shape_ref(), d.proto()) {
            (Some(shape), _) if shape.is_of_plain() => Some(shape.id()),
            (None, Some(proto)) => Some(proto.as_ptr().addr()),
            _ => None,
        }
    }

    /// Where property `text` of `o`, for which there is [`Self::id`], is as long as [`Places::changes`] stays the same.
    fn search<'scope>(o: JsObject<'scope>, text: &str) -> Option<Spot<'scope>> {
        /// So many prototypes to look at.
        const MOST: usize = 16;
        if text == "length" {
            return None;
        }
        let d = o.get();
        debug_assert!(d.fits_shape());
        if let Some(slot) = d.props().shape_ref().and_then(|shape| shape.find(text)) {
            return Some(Spot::Own(slot));
        }
        let mut above = d.proto();
        for _ in 0..MOST {
            let Some(p) = above else { break };
            let holder = p.get();
            // Whatever it is now, it is to be known when that changes.
            holder.watch();
            if !holder.is_plain() || holder.props().is_dict() {
                return None;
            }
            if let Some(slot) = holder.props().shape_ref().and_then(|of| of.find(text)) {
                return Some(Spot::Above(p, slot));
            }
            above = holder.proto();
        }
        above.is_none().then_some(Spot::Nowhere)
    }

    /// Marks the shapes that are here for the name with the number `name`: see [`ShapeMarks`].
    fn mark(&self, name: u32) {
        for &i in &*self.used.borrow() {
            for one in &self.pairs[usize::from(i)] {
                let Common { key, at } = one.get();
                if key >> Self::NAME_SHIFT == u64::from(name) && at & Self::OWN != 0 {
                    // SAFETY: what is here is about shapes that are still there: the table is emptied when any may have gone.
                    let shape = unsafe { ShapeKey::from_id((key & ((1 << Self::NAME_SHIFT) - 1)) as usize).shape() };
                    let from = at as u32 as usize;
                    let slot = if at >> Self::IN_STORE & 1 == 0 { (from - Layout::OBJECT_INLINE) / Layout::CELL } else { (from - Layout::STORE_CELLS) / Layout::CELL + Layout::INLINE_PROPS };
                    ShapeMarks::note(shape, slot);
                }
            }
        }
    }

    fn keep(&self, shape: usize, name: u32, at: u64) {
        let new = Common { key: shape as u64 | u64::from(name) << Self::NAME_SHIFT, at };
        let i = self.pair(shape, name);
        let [first, second] = &self.pairs[i];
        let mut used = self.used.borrow_mut();
        if used.is_empty() {
            SHARED.with_borrow_mut(|all| all.push(self));
        }
        let old = first.get();
        if old.key == 0 {
            used.push(u16::try_from(i).unwrap_or(u16::MAX));
        } else if old.key != new.key {
            second.set(old);
        }
        first.set(new);
    }

    fn empty(&self) {
        for i in self.used.borrow_mut().drain(..) {
            self.pairs[usize::from(i)].iter().for_each(|one| one.set(Common::default()));
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // At the end of the thread the list may be gone.
        let _ = SHARED.try_with(|all| all.borrow_mut().retain(|&other| !core::ptr::eq(other, self)));
    }
}

const _: () = assert!(Shared::SIZE <= 1 << 16 && size_of::<Common>() == 16 && Shared::NAME_SHIFT >= Place::ADDRESS_BITS);

/// The places by shape and tag, in pairs. A pair has the last two that belong there: with one, two that are asked for in turns would always
/// take it from each other.
#[repr(C, align(64))]
pub struct Places {
    /// What [`Places::changes`] was when something was last kept: with another number, nothing here holds.
    changes: Cell<u64>,
    /// What [`Place::shape`] is combined with since then. It comes again after so many changes, so the table is emptied then.
    stamp: Cell<u64>,
    pairs: Pairs,
    pub shared: Shared,
    instances: Instances,
}

/// Those that [`Places::keep_instance`] made since `changes` was this, one after the other.
struct Instances {
    changes: Cell<u64>,
    used: Cell<usize>,
    kept: [Cell<core::mem::MaybeUninit<Instance>>; Instance::KEPT],
}

impl Instances {
    /// The address of one like `new`, if there is room for it.
    fn address(&self, new: Instance) -> Option<*const Instance> {
        if self.changes.replace(CHANGES.get()) != CHANGES.get() {
            // Nothing leads to them any more.
            self.used.set(0);
        }
        let used = self.used.get();
        // SAFETY: so many were written.
        let same = |kept: &&Cell<core::mem::MaybeUninit<Instance>>| unsafe { kept.get().assume_init() } == new;
        if let Some(kept) = self.kept[..used].iter().find(same) {
            return Some(kept.as_ptr().cast());
        }
        let next = self.kept.get(used)?;
        next.set(core::mem::MaybeUninit::new(new));
        self.used.set(used + 1);
        Some(next.as_ptr().cast_const().cast())
    }
}

#[repr(C, align(64))]
struct Pairs([[Cell<Place>; 2]; Places::SIZE]);

impl Places {
    /// How many pairs there are.
    pub const SIZE: usize = 1 << 13;
    pub const CHANGES: usize = core::mem::offset_of!(Self, changes);
    pub const STAMP: usize = core::mem::offset_of!(Self, stamp);
    pub const SHARED: usize = core::mem::offset_of!(Self, shared) + core::mem::offset_of!(Shared, pairs);
    pub const PAIRS: usize = core::mem::offset_of!(Self, pairs);
    /// The size of a pair, and of one of it.
    pub const PAIR: usize = size_of::<[Place; 2]>();
    pub const PLACE: usize = size_of::<Place>();
    pub const SHAPE: usize = core::mem::offset_of!(Place, shape);
    pub const TAG: usize = core::mem::offset_of!(Place, tag);
    /// If this is not negative, it is the address of the cell, and [`Self::WITH`] the prototype that the object has to have.
    pub const CELL: usize = core::mem::offset_of!(Place, cell);
    pub const WITH: usize = core::mem::offset_of!(Place, with);
    /// Which bit of [`Self::CELL`] says that the cell is in the object's store.
    pub const IN_STORE: u32 = Place::IN_STORE.trailing_zeros();
    /// Where in [`Self::CELL`] is how many bytes from the start it is, and how many bits that has. The bits before are an address.
    pub const AT: u32 = Place::ADDRESS_BITS;
    pub const AT_BITS: u32 = Place::AT_BITS;
    /// The place is at the shape, exclusive or the tag turned left by the first, times the second, of which the upper bits count. So turned, the
    /// numbers of names and instructions are where shapes that were made together do not differ.
    pub const TURN: u32 = 40;
    pub const FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
    /// An instruction's tag is its number shifted by this, plus the address of the data of its function.
    pub const NUMBER_SHIFT: u32 = 48;
    /// Instructions with this number and those after it have no tag: what begins so is a name or a key.
    pub const NUMBERS: u32 = 0x7000;
    /// The tag of the name of a property that is read is its number plus this, that of one that is written plus the second, and that of one that is
    /// defined plus the third.
    pub const NAME_READ: u64 = 0x7000 << Self::NUMBER_SHIFT;
    pub const NAME_WRITTEN: u64 = 0x7001 << Self::NUMBER_SHIFT;
    pub const NAME_DEFINED: u64 = 0x7002 << Self::NUMBER_SHIFT;
    /// The tag of the name of a property that is known not to be there is its number plus this.
    pub const NAME_MISSING: u64 = 0x7004 << Self::NUMBER_SHIFT;
    /// The tag of the property `length` of ordinary objects that is read: whoever has it looks for [`Layout::OBJECT_ORDINARY_BIT`], as others have
    /// a `length` that is not among their properties, though an array may have the same shape as an ordinary object.
    pub const LENGTH_READ: u64 = 0x7003 << Self::NUMBER_SHIFT;
    /// The tag of a key that is a text is the text, as a value; that of a whole number is the number plus this. No value begins so.
    pub const NUMBER_KEY: u64 = 0xFFFF << ValueBits::TAG_SHIFT;
    /// The tag of a key for what may be written there is that of what is read, exclusive or this.
    pub const WRITTEN_KEY: u64 = 1 << 63;
    /// The tag of the name of a private field for objects that get it is that of what is read, exclusive or this: no address is odd. What is read or written has
    /// to be there, else that is an error, so nothing is kept for one that is missing.
    pub const DEFINED_KEY: u64 = 1;

    /// A table, made where it is to be.
    pub fn new() -> Box<Self> {
        let mut made = Box::<Self>::new_zeroed();
        // SAFETY: cells of numbers are zeros at first, and the list is made before anybody looks.
        unsafe {
            (&raw mut (*made.as_mut_ptr()).shared.used).write(RefCell::default());
            made.assume_init()
        }
    }

    /// The number to compare that of the table with, on this thread and as long as it runs.
    pub fn changes() -> *const u64 {
        CHANGES.with(Cell::as_ptr)
    }

    /// The tag of instruction `pc` of the function whose data is at `code`, unless that has very many.
    #[inline]
    pub fn tag(code: usize, pc: u32) -> Option<u64> {
        (pc < Self::NUMBERS).then(|| (code as u64).wrapping_add(u64::from(pc) << Self::NUMBER_SHIFT))
    }

    /// The tag of a property that is named by `key`, whichever instruction asks.
    #[inline]
    pub fn key_tag(key: Value<'_>) -> Option<u64> {
        match key.kind() {
            ValueKind::String(_) => Some(key.bits()),
            ValueKind::Number(n) => crate::index_of_number(n).map(|i| Self::NUMBER_KEY | u64::from(i)),
            _ => None,
        }
    }

    /// The tag of the private field with the name `key`.
    #[inline]
    pub fn private_tag(key: crate::JsSymbol<'_>) -> u64 {
        Value::Symbol(key).bits()
    }

    /// What stands in [`Place::shape`] for `d` beside the stamp, if it can be known by that.
    #[inline]
    pub fn kind(d: &Object<'_>) -> Option<usize> {
        d.props().shape_id().or_else(|| d.proto().filter(|_| !d.props().is_dict()).map(|p| p.as_ptr().addr()))
    }

    #[inline]
    fn pair(&self, shape: usize, tag: u64) -> &[Cell<Place>; 2] {
        let mixed = (shape as u64 ^ tag.rotate_left(Self::TURN)).wrapping_mul(Self::FACTOR);
        &self.pairs.0[(mixed >> (u64::BITS - Self::SIZE.trailing_zeros())) as usize]
    }

    /// The mark of properties called `text`, the name with the number `name`, for an instruction that `writes` one or one that reads: see [`ShapeMarks`].
    /// Shapes get it when machine code does not find here what it wants, which is so for all from now on that are not marked now.
    pub fn mark(&self, name: u32, text: &str, writes: bool) -> Option<u16> {
        let (mark, first) = ShapeMarks::number(text, writes)?;
        if first {
            self.shared.mark(name);
            if writes {
                self.changes.set(0);
            }
        }
        Some(mark)
    }

    /// Keeps what `cell` and `with` say, see [`Place`], for `tag` and `shape`.
    fn set(&self, shape: usize, tag: u64, cell: u64, with: usize) {
        if self.changes.replace(CHANGES.get()) != CHANGES.get() {
            self.stamp.set(self.stamp.get().wrapping_add(1 << Place::ADDRESS_BITS));
            if self.stamp.get() == 0 {
                self.forget();
            }
        }
        let now = self.stamp.get();
        let new = Place { shape: shape as u64 | now, tag, cell, with: with as u64 };
        let [first, second] = self.pair(shape, tag);
        let old = first.get();
        if (old.shape, old.tag) != (new.shape, tag) && old.shape >> Place::ADDRESS_BITS == now >> Place::ADDRESS_BITS {
            second.set(old);
        }
        first.set(new);
    }

    /// What is in the cell of the property that `tag` is for in `o`, be it a value or not, if it is known where that is.
    #[inline]
    pub fn find<'scope>(&self, o: JsObject<'scope>, tag: u64) -> Option<Value<'scope>> {
        let d = o.get();
        let shape = Self::kind(d)?;
        let want = shape as u64 | self.stamp.get();
        let place = self.pair(shape, tag).iter().map(Cell::get).find(|place| (place.shape, place.tag) == (want, tag))?;
        if self.changes.get() != CHANGES.get() || !d.is_plain() {
            return None;
        }
        if place.cell & Place::OWN != 0 {
            return if place.with == 0 { d.props().raw(place.slot()) } else { None };
        }
        if d.proto().map_or(0, |p| p.as_ptr().addr()) as u64 != place.with {
            return None;
        }
        // SAFETY: nothing moved, and the object with the cell has the properties that it had.
        Some(unsafe { &*core::ptr::with_exposed_provenance::<ValueCell<'scope>>(place.cell as usize) }.get())
    }

    /// Keeps for [`Self::find`] that the property is in `slot` of `o` or of the prototype so many steps `above` it, or that neither `o` nor any
    /// of its prototypes has it, if there is no slot. The caller has just found it so, and there are only objects whose properties are where
    /// those of an ordinary one are.
    pub fn keep(&self, o: JsObject<'_>, tag: u64, above: usize, slot: Option<usize>) {
        let d = o.get();
        let Some(shape) = Self::kind(d) else { return };
        if self.has(d, shape, tag, slot.filter(|_| above == 0)) {
            return;
        }
        let (cell, with);
        if let Some(slot) = slot.filter(|_| above == 0) {
            // All objects of the shape have a store of one piece then, if they have one.
            if slot >= Layout::INLINE_PROPS && !(d.props().len() <= Layout::INLINE_PROPS + Layout::PROPERTY_CELLS && matches!(d.props().leaf(), Some(Some(_)))) {
                return;
            }
            if let Some(shape) = d.props().shape_ref() {
                ShapeMarks::note(shape, slot);
            }
            (cell, with) = (Place::own(slot), 0);
        } else {
            let mut holder = o;
            let mut left = slot.map(|_| above);
            while left != Some(0) {
                let Some(p) = holder.get().proto() else { break };
                p.get().watch();
                holder = p;
                left = left.map(|n| n - 1);
            }
            let at = match (slot, left) {
                (None, _) => (&raw const NOTHING).expose_provenance(),
                (Some(slot), Some(0)) => {
                    let Some(cell) = holder.get().props().place(slot) else { return };
                    cell.expose_provenance()
                }
                _ => return,
            };
            (cell, with) = (at as u64, d.proto().map_or(0, |p| p.as_ptr().addr()));
        }
        self.set(shape, tag, cell, with);
    }

    /// Whether that is here: `own` is the slot of the property if it is one of `d` itself.
    #[inline]
    fn has(&self, d: &Object<'_>, shape: usize, tag: u64, own: Option<usize>) -> bool {
        let want = shape as u64 | self.stamp.get();
        self.changes.get() == CHANGES.get()
            && self.pair(shape, tag).iter().map(Cell::get).find(|place| (place.shape, place.tag) == (want, tag)).is_some_and(|place| match own {
                Some(slot) => (place.cell, place.with) == (Place::own(slot), 0),
                None => place.cell & Place::OWN == 0 && place.with == d.proto().map_or(0, |p| p.as_ptr().addr()) as u64,
            })
    }

    /// Keeps for machine code that the instruction with `tag` has just given `o`, for which [`Self::kind`] was `kind`, the property in `slot`. If that was
    /// an assignment, none of the objects above `o` is anything but plain, and none has the property, or the first that does has it as data that may be written.
    pub fn keep_added(&self, o: JsObject<'_>, tag: u64, kind: usize, slot: usize) {
        let d = o.get();
        let (Some(to), true) = (d.props().shape_id(), d.is_plain() && slot < Layout::INLINE_PROPS + Layout::PROPERTY_CELLS) else { return };
        let mut above = d.proto();
        let proto = above.map_or(0, |p| p.as_ptr().addr());
        while let Some(p) = above {
            p.get().watch();
            above = p.get().proto();
        }
        self.set(kind, tag, Place::own(slot) | proto as u64, to);
    }

    /// Keeps that instruction `tag` found `o` to be what it wants, which it stays.
    pub fn keep_fine(&self, o: JsObject<'_>, tag: u64) {
        self.set(o.as_ptr().addr(), tag, 0, 0);
    }

    /// Keeps whether objects like `o` are instances of `f`. The tag is `f` as a value then, which no other tag is. As for [`Self::keep`], the
    /// caller has just found it so, `f` has to be watched, and no object above `o` asks a proxy. Unless it `stays`, `f` may get another prototype.
    pub(crate) fn keep_instance(&self, o: JsObject<'_>, f: JsObject<'_>, is: bool, stays: bool) {
        let d = o.get();
        let Some(shape) = Self::kind(d) else { return };
        let tag = Value::from(f).bits();
        let mut above = d.proto();
        let proto = above.map_or(0, |p| p.as_ptr().addr());
        while let Some(p) = above {
            p.get().watch();
            above = p.get().proto();
        }
        let mut kept = &raw const IS_INSTANCE[usize::from(is)];
        if !stays {
            // The record leads into its storage, which must not move unnoticed: `Function.prototype` can be asked for too, which nobody watches otherwise.
            f.get().watch();
            let props = f.get().props();
            let Some(at) = props.position("prototype").and_then(|slot| props.place(slot)) else { return };
            // SAFETY: the cell of a property that is there.
            let want = unsafe { &*at }.get().bits();
            let Some(made) = self.instances.address(Instance { is: if is { ValueBits::TRUE } else { ValueBits::FALSE }, at: at.cast(), want }) else { return };
            kept = made;
        }
        let cell = kept.expose_provenance();
        self.set(shape, tag, cell as u64, proto);
    }

    /// What stands in [`Place::shape`] for all that are no objects.
    pub const NO_OBJECT: usize = 1;

    /// Keeps that what is no object is no instance of `f`, which has to be watched.
    pub(crate) fn keep_no_instance(&self, f: JsObject<'_>) {
        let tag = Value::from(f).bits();
        self.set(Self::NO_OBJECT, tag, 0, 0);
    }

    /// What stands in [`Place::shape`] for a value that is a text, a number or a boolean value and has the prototype `proto`: each page has its own. No
    /// other address there is odd.
    fn primitive(v: Value<'_>, proto: JsObject<'_>) -> Option<usize> {
        let known = matches!(v.kind(), crate::ValueKind::String(_) | crate::ValueKind::Number(_) | crate::ValueKind::Bool(_));
        known.then(|| proto.as_ptr().addr() | 1)
    }

    /// As [`Self::find`] for what no object is, and has the prototype `proto`.
    #[inline]
    pub fn find_of_primitive<'scope>(&self, v: Value<'scope>, proto: JsObject<'scope>, tag: u64) -> Option<Value<'scope>> {
        let kind = Self::primitive(v, proto)?;
        let want = kind as u64 | self.stamp.get();
        let place = self.pair(kind, tag).iter().map(Cell::get).find(|place| (place.shape, place.tag) == (want, tag))?;
        if self.changes.get() != CHANGES.get() {
            return None;
        }
        // SAFETY: as in `find`.
        Some(unsafe { &*core::ptr::with_exposed_provenance::<ValueCell<'scope>>(place.cell as usize) }.get())
    }

    /// Looks up property `text` of `v`, a text, a number or a boolean value, whose prototype is `proto`, and keeps it for [`Self::find_of_primitive`], if
    /// there is a value or nothing at all.
    pub fn look_of_primitive<'scope>(&self, mc: &crate::Mutation<'scope>, v: Value<'scope>, proto: JsObject<'scope>, tag: u64, text: &str) -> Option<Value<'scope>> {
        let kind = Self::primitive(v, proto)?;
        // A text has these itself.
        if v.as_string().is_some() && (text == "length" || crate::index_of_str(text).is_some()) {
            return None;
        }
        let mut holder = proto;
        let (found, cell) = loop {
            let d = holder.get();
            // The first one stands for an empty text, a number or a boolean value, which no other name finds.
            if !core::ptr::eq(d, proto.get()) && !(d.is_plain() && d.has_ordinary_properties()) {
                return None;
            }
            if d.props().is_dict() {
                d.settle(mc);
            }
            d.watch();
            if let Some(i) = d.props().position(text) {
                break (d.props().read_data(i)?, d.props().place(i)?.expose_provenance());
            }
            let Some(next) = d.proto() else { break (Value::Undefined, (&raw const NOTHING).expose_provenance()) };
            holder = next;
        };
        self.set(kind, tag, cell as u64, 0);
        Some(found)
    }

    /// The functions that tags are of go, or a stamp is about to come again.
    pub fn forget(&self) {
        self.pairs.0.iter().flatten().for_each(|place| place.set(Place::default()));
    }
}

const _: () = assert!(size_of::<Place>() == 32 && size_of::<ValueCell<'static>>() == Layout::CELL);
const _: () = assert!(ValueTag::ACCESSOR == ValueTag::LAZY + 1);
const _: () = assert!((ValueBits::boxed(ValueTag::CONTEXT, 0) >> ValueBits::TAG_SHIFT) < 0xFFFF && ValueBits::boxed(ValueTag::STRING, 0) >> 63 == 1 && ValueBits::boxed(ValueTag::SYMBOL, 0) >> 63 == 1);
const _: () = assert!(Object::PROTO_OFFSET < 64);
