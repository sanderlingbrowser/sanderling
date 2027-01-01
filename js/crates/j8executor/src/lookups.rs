//! Where the named properties of objects of many shapes are, for the instructions whose own cache ([`crate::ic::Ic`]) holds one.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::hash::{BuildHasherDefault, Hasher};
use std::collections::HashMap;

use j8framework::{IndexText, JsObject, Mutation, Places, Scope, Slot, Trap, Value, ValueKind, Walk};

use crate::ic::{self, Ic};

/// Which name an instruction is for: the same number for the same text in all functions, or 0 if there were too many.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct Name(pub u32);

impl Name {
    /// The tag for [`Places`] of what is read, or [`Places::NAME_WRITTEN`] or [`Places::NAME_DEFINED`] for `what`.
    #[inline]
    fn tag(self, what: u64) -> Option<u64> {
        (self.0 != 0).then_some(what | u64::from(self.0))
    }

    /// What stands for it in [`Lookup::name`], where keys go by their addresses.
    #[inline]
    fn known(self) -> u64 {
        Places::NAME_READ | u64::from(self.0)
    }
}

/// What a lookup found, by the address of the receiver's shape and [`Name::known`].
#[derive(Clone, Copy, Default)]
pub struct Lookup {
    pub shape: usize,
    pub name: u64,
    /// The shapes of the prototypes up to the one with the property, or of all if there is none with it.
    pub chain: [usize; Self::DEPTH],
    pub slot: u32,
    pub depth: u8,
    pub kind: Kind,
}

/// What a [`Lookup`] came to.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Data,
    Accessor,
    /// There is no property with the name.
    Absent,
}

/// What an object has for a name.
#[derive(Clone, Copy)]
pub enum Found<'scope> {
    Value(Value<'scope>),
    Getter(JsObject<'scope>),
}

impl<'scope> Found<'scope> {
    #[inline]
    pub fn value(self) -> Option<Value<'scope>> {
        match self {
            Self::Value(v) => Some(v),
            Self::Getter(_) => None,
        }
    }
}

impl Lookup {
    pub const DEPTH: usize = ic::DEPTH;
}

/// Where a store puts the property with a name in objects of a shape.
#[derive(Clone, Copy, Default)]
pub struct Stored {
    pub shape: usize,
    pub name: u64,
    /// The shape after the property was added, or 0 if objects of the shape have it.
    pub to: usize,
    /// The shapes of all prototypes, which have no such property, and 0 after the last. Of those there is only the first if nothing was added.
    pub chain: [usize; Lookup::DEPTH],
    pub slot: u32,
    /// The last of these prototypes is not that of all, but has such a property, as data that may be written.
    pub over: bool,
}

/// What a getter that always gives the same gave for an object.
#[derive(Clone, Copy, Default)]
struct Constant {
    object: usize,
    getter: usize,
    value: u64,
}

/// Where a dictionary has the property with a name.
#[derive(Clone, Copy, Default)]
struct InDict {
    /// See [`j8framework::Props::dict_stamp`].
    stamp: u64,
    name: Name,
    place: u32,
}

/// The shape and the key of lookups that came once, where another one was found that they do not take the place of yet.
struct Keyed([Cell<(usize, u64)>; Self::SIZE]);

impl Keyed {
    const SIZE: usize = 1 << 8;
}

impl Default for Keyed {
    fn default() -> Self {
        Self([const { Cell::new((0, 0)) }; Self::SIZE])
    }
}

/// Sanderling: fast non-cryptographic FxHash-style hasher for property-name interning in
/// `Lookups::names`, avoiding SipHash overhead and `BTreeMap` O(log n) `memcmp` chains.
#[derive(Default)]
struct NameHasher(u64);

impl Hasher for NameHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
            h = (h.rotate_left(5) ^ u64::from_ne_bytes(*chunk)).wrapping_mul(K);
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<4>() {
            h = (h.rotate_left(5) ^ u64::from(u32::from_ne_bytes(*chunk))).wrapping_mul(K);
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<2>() {
            h = (h.rotate_left(5) ^ u64::from(u16::from_ne_bytes(*chunk))).wrapping_mul(K);
            bytes = rest;
        }
        if let Some(&b) = bytes.first() {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(K);
    }
}

/// A table with a place for each lookup, which the last one there has. Addresses are only good until a collection, so it starts anew after each.
#[derive(Default)]
pub struct Lookups {
    table: Cell<Option<Box<[Cell<Lookup>]>>>,
    /// Made when machine code first runs.
    places: OnceCell<Box<Places>>,
    // Sanderling: O(1) FxHash-backed `HashMap` replaces `BTreeMap` to eliminate log-n `memcmp` overhead.
    names: RefCell<HashMap<Box<str>, Name, BuildHasherDefault<NameHasher>>>,
    /// The last of the names.
    last: Cell<u32>,
    stored: Cell<Option<Box<[Cell<Stored>]>>>,
    constants: [Cell<Constant>; Self::CONSTANTS],
    /// Where names are in dictionaries, once one is read. This stays true whatever is collected.
    in_dicts: OnceCell<Box<[Cell<InDict>]>>,
    keyed: Keyed,
    /// The numbers of `get` and `set`, once they are asked for.
    traps: [Cell<Name>; 2],
    pub walk: Walk,
    /// See [`Mutation::generation`].
    generation: Cell<u64>,
}

/// Which of `size` places, a power of two, what goes by the addresses `x` and `y` has. Addresses of what was made together often differ by
/// large powers of two only, so all their bits have to count.
#[inline]
pub fn spread(x: usize, y: u64, size: usize) -> usize {
    const ODD: u64 = 0x9E37_79B9_7F4A_7C15;
    let mixed = (x as u64 ^ y.rotate_left(32)).wrapping_mul(ODD);
    (mixed ^ (mixed >> 32)).wrapping_mul(ODD) as usize >> (usize::BITS - size.trailing_zeros())
}

impl Lookups {
    const SIZE: usize = 1 << 14;
    const STORED: usize = 1 << 12;
    const CONSTANTS: usize = 1 << 5;
    /// So many names are kept when the code with some goes.
    const NAMES: usize = 1 << 16;
    /// The most properties of a dictionary that gets a shape again.
    const MOST: usize = 1024;
    const IN_DICTS: usize = 1 << 13;
    /// The `depth` of a lookup that was not done yet.
    const MARK: u8 = u8::MAX;

    /// The code with the names goes.
    pub fn forget(&self) {
        self.table.set(None);
        self.places.get().into_iter().for_each(|places| places.forget());
        self.stored.set(None);
        // Functions that stay know the numbers of theirs, which no other name gets.
        if self.names.borrow().len() > Self::NAMES {
            self.names.take();
        }
    }

    /// The number of `name`.
    // Sanderling: hot path for JIT/interpreter property-name interning; use shared `borrow()` +
    // O(1) hash lookup inline and split first-time insertion into a `#[cold]` helper.
    #[inline]
    pub fn name(&self, name: &str) -> Name {
        if let Some(&known) = self.names.borrow().get(name) {
            return known;
        }
        self.insert_name(name)
    }

    #[cold]
    fn insert_name(&self, name: &str) -> Name {
        let mut names = self.names.borrow_mut();
        if let Some(&known) = names.get(name) {
            return known;
        }
        let Some(next) = self.last.get().checked_add(1) else { return Name::default() };
        self.last.set(next);
        names.insert(name.into(), Name(next));
        Name(next)
    }

    /// Starts anew if there was a collection.
    #[inline]
    fn renew(&self, mc: &Mutation<'_>) {
        if self.generation.replace(mc.generation()) != mc.generation() {
            // SAFETY: only this thread looks at the tables, and no reference to them outlives a call of a method here.
            let (table, stored) = unsafe { ((*self.table.as_ptr()).as_ref(), (*self.stored.as_ptr()).as_ref()) };
            table.into_iter().flatten().for_each(|place| place.set(Lookup::default()));
            stored.into_iter().flatten().for_each(|place| place.set(Stored::default()));
            self.constants.iter().for_each(|place| place.set(Constant::default()));
            self.keyed.0.iter().for_each(|place| place.set((0, 0)));
        }
    }

    #[inline]
    fn constant_place(&self, object: usize, getter: usize) -> &Cell<Constant> {
        &self.constants[spread(object, getter as u64, Self::CONSTANTS)]
    }

    /// What `getter`, which always gives the same for an object, gave for `o` since the last collection.
    #[inline]
    pub fn constant<'scope>(&self, generation: u64, o: JsObject<'scope>, getter: JsObject<'scope>) -> Option<Value<'scope>> {
        let (object, getter) = (o.as_ptr().addr(), getter.as_ptr().addr());
        let kept = self.constant_place(object, getter).get();
        // SAFETY: nothing was collected since it was a value of this heap.
        (self.generation.get() == generation && (kept.object, kept.getter) == (object, getter)).then(|| unsafe { Value::from_bits(kept.value) })
    }

    /// Keeps `value` for [`Self::constant`].
    pub fn keep_constant<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, getter: JsObject<'scope>, value: Value<'scope>) {
        self.renew(mc);
        let (object, getter) = (o.as_ptr().addr(), getter.as_ptr().addr());
        self.constant_place(object, getter).set(Constant { object, getter, value: value.bits() });
    }

    /// Where instructions found properties in objects of many shapes.
    #[inline]
    pub fn places(&self) -> &Places {
        self.places.get_or_init(Places::new)
    }

    /// The property `name` of `o`, if it was there in an object of this shape before.
    #[inline]
    pub fn near<'scope>(&self, o: JsObject<'scope>, name: Name) -> Option<Found<'scope>> {
        let v = self.places.get()?.find(o, name.tag(Places::NAME_READ)?)?;
        match Slot::decode(v) {
            Slot::Accessor { get, .. } => Some(get.map_or(Found::Value(Value::Undefined), Found::Getter)),
            Slot::Data(v) => v.as_lazy().is_none().then_some(Found::Value(v)),
        }
    }

    /// Whether the `handler` of a proxy has a function of a script as its trap `get`, or `set`, if looking for that shows nowhere.
    pub fn has_trap(&self, handler: JsObject<'_>, set: bool) -> bool {
        /// How many objects to look at.
        const DEEP: usize = 3;
        let of_script = |v: Value<'_>| v.as_object().is_some_and(|f| f.closure().is_some());
        let text = if set { Trap::Set } else { Trap::Get }.name();
        let number = &self.traps[usize::from(set)];
        if number.get() == Name::default() {
            number.set(self.name(text));
        }
        if let Some(found) = self.near(handler, number.get()) {
            return matches!(found, Found::Value(v) if of_script(v));
        }
        let (mut holder, mut settled) = (handler, true);
        for above in 0..DEEP {
            let d = holder.get();
            if !d.has_ordinary_properties() {
                return false;
            }
            settled &= d.is_plain() && !d.props().is_dict();
            if let Some(slot) = d.props().position(text) {
                let found = !d.props().is_dict() && d.props().read_data(slot).is_some_and(of_script);
                if let (true, true, Some(places), Some(tag)) = (found, settled, self.places.get(), number.get().tag(Places::NAME_READ)) {
                    places.keep(handler, tag, above, Some(slot));
                }
                return found;
            }
            let Some(next) = d.proto() else { return false };
            holder = next;
        }
        false
    }

    /// The property `name` that `v`, which is no object, gets from its prototype, if that is a value.
    pub fn of_primitive<'scope>(&self, a: &Scope<'scope, '_>, v: Value<'scope>, name: Name, text: &str) -> Option<Value<'scope>> {
        let (places, tag, proto) = (self.places.get()?, name.tag(Places::NAME_READ)?, a.proto_of(v)?);
        let found = places.find_of_primitive(v, proto, tag).or_else(|| places.look_of_primitive(a.mc, v, proto, tag, text))?;
        found.as_lazy().is_none().then_some(found)
    }

    /// As [`Self::of_primitive`], if it was found before.
    #[inline]
    pub fn known_of_primitive<'scope>(&self, a: &Scope<'scope, '_>, v: Value<'scope>, name: Name) -> Option<Value<'scope>> {
        let (places, tag, proto) = (self.places.get()?, name.tag(Places::NAME_READ)?, a.proto_of(v)?);
        places.find_of_primitive(v, proto, tag).filter(|found| found.as_lazy().is_none())
    }

    /// The property of `o` was looked up without a cache, as those know only shapes. A dictionary that this happens to as often as it has properties
    /// gets a shape, which costs about as much as that did.
    pub fn note_slow<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) {
        let d = o.get();
        if !d.props().is_dict() || !d.has_ordinary_properties() || d.props().len() > Self::MOST {
            return;
        }
        if d.props().dict_read() {
            d.settle_alone(mc);
        }
    }

    /// The own property `text`, whose number is `name`, of `o` if that is an ordinary object with its properties in a dictionary. Objects with thousands of
    /// names stay ones, and scripts of Google keep all their functions in one.
    #[inline]
    pub fn in_dict<'scope, 't>(&self, o: JsObject<'scope>, name: Name, text: impl FnOnce() -> &'t str) -> Option<Found<'scope>> {
        let d = o.get();
        let stamp = d.props().dict_stamp()?;
        if !d.is_plain() || !d.has_ordinary_properties() || name == Name::default() {
            return None;
        }
        let places = self.in_dicts.get_or_init(|| (0..Self::IN_DICTS).map(|_| Cell::default()).collect::<Vec<_>>().into());
        let place = &places[Self::in_dicts_place(stamp, name)];
        let mut kept = place.get();
        if (kept.stamp, kept.name) != (stamp, name) {
            kept = InDict { stamp, name, place: u32::try_from(d.props().position(text())?).ok()? };
            place.set(kept);
        }
        match d.props().dict_slot(stamp, kept.place as usize, Self::MOST)? {
            Slot::Data(v) => v.as_lazy().is_none().then_some(Found::Value(v)),
            Slot::Accessor { get, .. } => Some(get.map_or(Found::Value(Value::Undefined), Found::Getter)),
        }
    }

    /// Has machine code find property `name` of `o` by itself, after [`Self::in_dict`] found it, if `o` is to stay a dictionary.
    #[inline]
    pub fn share_in_dict(&self, o: JsObject<'_>, name: Name) {
        let Some(places) = self.places.get() else { return };
        // Sanderling: avoid borrowing the dictionary (`dict_stamp` + `len`) when `(dict, name)` is
        // already cached live in `Shared`.
        if places.shared.has_in_dict(o, name.0) {
            return;
        }
        self.share_in_dict_miss(places, o, name);
    }

    fn share_in_dict_miss(&self, places: &Places, o: JsObject<'_>, name: Name) {
        let props = o.get().props();
        if let (Some(kept), Some(stamp)) = (self.in_dicts.get(), props.dict_stamp())
            && props.len() > Self::MOST
            && let kept = kept[Self::in_dicts_place(stamp, name)].get()
            && (kept.stamp, kept.name) == (stamp, name)
        {
            places.shared.keep_in_dict(o, name.0, stamp, kept.place as usize);
        }
    }

    #[expect(clippy::cast_possible_truncation, reason = "to spread by")]
    fn in_dicts_place(stamp: u64, name: Name) -> usize {
        spread(stamp as usize, u64::from(name.0), Self::IN_DICTS)
    }

    /// The getter that `holder` has at `slot`, if there is an accessor. One without gives `undefined`.
    #[inline]
    pub fn getter<'scope>(holder: JsObject<'scope>, slot: u32) -> Option<Found<'scope>> {
        match holder.get().props().slot(slot as usize) {
            Slot::Accessor { get, .. } => Some(get.map_or(Found::Value(Value::Undefined), Found::Getter)),
            Slot::Data(_) => None,
        }
    }

    /// As [`Self::near`] or else [`Self::get`], for an instruction with the cache `ic`, which finds out what comes to it.
    #[inline]
    pub fn find<'scope>(&self, a: &Scope<'scope, '_>, ic: &Ic, o: JsObject<'scope>, name: Name) -> Option<Found<'scope>> {
        let near = if ic.met_many() { self.near(o, name) } else { None };
        near.or_else(|| self.get(a, ic, o, name))
    }

    /// The property `text`, whose number is `name`, of `front`, an ordinary object that is asked before the one that it is the prototype of (see
    /// [`j8framework::Exotic::front`]), if there is one and it is easy to find again.
    #[inline]
    pub fn of_front<'scope>(&self, a: &Scope<'scope, '_>, (front, added): (JsObject<'scope>, Option<JsObject<'scope>>), name: Name, text: &str) -> Option<Found<'scope>> {
        if let Some(added) = added
            && !self.is_missing(added, name, text)
        {
            return None;
        }
        let found = match self.near(front, name) {
            Some(found) => found,
            None => self.look_in_front(a, front, name, text)?,
        };
        // Nothing may be there either, and then the other object is to be asked.
        (!matches!(found, Found::Value(v) if matches!(v.kind(), ValueKind::Undefined))).then_some(found)
    }

    /// Whether `o`, an ordinary object without a prototype, is known not to have the property `text`, whose number is `name`.
    #[inline]
    fn is_missing(&self, o: JsObject<'_>, name: Name, text: &str) -> bool {
        let (Some(places), Some(tag)) = (self.places.get(), name.tag(Places::NAME_MISSING)) else { return false };
        places.find(o, tag).is_some() || {
            let d = o.get();
            let missing = d.is_plain() && d.has_ordinary_properties() && d.proto().is_none() && d.props().position(text).is_none();
            if missing {
                places.keep(o, tag, 0, None);
            }
            missing
        }
    }

    #[cold]
    fn look_in_front<'scope>(&self, a: &Scope<'scope, '_>, front: JsObject<'scope>, name: Name, text: &str) -> Option<Found<'scope>> {
        name.tag(Places::NAME_READ)?;
        let d = front.get();
        if text.starts_with(|c: char| c.is_ascii_digit() || c == '-') || !d.is_plain() || !d.has_ordinary_properties() {
            return None;
        }
        if d.props().is_dict() {
            d.settle(a.mc);
        }
        let ic = Ic::default();
        ic.fill_get(a.mc, front, text);
        let found = ic.lookup(name.known()).filter(|found| found.kind != Kind::Absent)?;
        self.keep_near(front, &found, name);
        Ic::follow(front, &found)
    }

    /// Has machine code find property `text`, whose number is `name`, by itself in all objects of the shape of `o`, if it can.
    #[inline]
    pub fn share(&self, o: JsObject<'_>, name: Name, text: &str) {
        if let Some(places) = self.places.get() {
            places.shared.look(o, name.0, text);
        }
    }

    /// As [`Self::share`], for an accessor above `o` whose `getter` only returns property `inner` of the object.
    pub fn share_given(&self, o: JsObject<'_>, name: Name, text: &str, getter: JsObject<'_>, inner: &str) {
        if let Some(places) = self.places.get() {
            places.shared.look_given(o, name.0, text, getter, inner);
        }
    }

    /// Keeps `found`, a lookup of `name` in `o`, for [`Self::near`].
    fn keep_near(&self, o: JsObject<'_>, found: &Lookup, name: Name) {
        if let (Some(places), Some(tag)) = (self.places.get(), name.tag(Places::NAME_READ)) {
            places.keep(o, tag, usize::from(found.depth), (found.kind != Kind::Absent).then_some(found.slot as usize));
        }
    }

    /// The property `length` of the ordinary object `o`, if it or a prototype near it has one that is a value, or none has one, and there are only ordinary objects up to that:
    /// others have a `length` that is not among their properties. Machine code finds it from now on.
    pub fn length<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) -> Option<Value<'scope>> {
        /// As far as [`Ic`] goes.
        const MOST: usize = 8;
        let mut holder = o;
        for above in 0..MOST {
            let d = holder.get();
            if !d.is_plain() || !d.has_ordinary_properties() {
                return None;
            }
            if d.props().is_dict() {
                if above == 0 {
                    return None;
                }
                d.settle(mc);
            }
            if let Some(i) = d.props().position("length") {
                let found = d.props().read_data(i)?;
                if let Some(places) = self.places.get() {
                    places.keep(o, Places::LENGTH_READ, above, Some(i));
                }
                return Some(found);
            }
            let Some(next) = d.proto() else {
                if let Some(places) = self.places.get() {
                    places.keep(o, Places::LENGTH_READ, above, None);
                }
                return Some(Value::Undefined);
            };
            holder = next;
        }
        None
    }

    /// Keeps for [`Self::near`] what `ic` has just found in `o` for `name`.
    #[cold]
    pub fn keep_found(&self, ic: &Ic, o: JsObject<'_>, name: Name) {
        if let Some(found) = ic.lookup(name.known()).filter(|_| o.is_plain()) {
            self.keep_near(o, &found, name);
        }
    }

    /// Where it is noted what property `name` is of objects of `shape`. Those without properties are told apart by the shape `above` them.
    fn place(&self, mc: &Mutation<'_>, shape: usize, name: u64, above: impl FnOnce() -> usize) -> &Cell<Lookup> {
        let shape = if shape == ic::EMPTY { above() } else { shape };
        self.renew(mc);
        // SAFETY: as in `renew`.
        let table = unsafe { &mut *self.table.as_ptr() };
        let table = table.get_or_insert_with(|| (0..Self::SIZE).map(|_| Cell::default()).collect::<Vec<_>>().into());
        &table[spread(shape, name, Self::SIZE)]
    }

    /// The property `name` of `o`, if it was looked up in an object of this shape before. `ic` keeps it if it holds nothing yet, and
    /// [`Self::near`] finds it from now on.
    #[inline]
    pub fn get<'scope>(&self, a: &Scope<'scope, '_>, ic: &Ic, o: JsObject<'scope>, name: Name) -> Option<Found<'scope>> {
        let shape = ic::addr(o.get());
        if o.get().props().is_dict() || !ic::readable(o) {
            return None;
        }
        let lookup = self.place(a.mc, shape, name.known(), || o.get().proto().map_or(0, |p| ic::addr(p.get()))).get();
        if (lookup.shape, lookup.name) != (shape, name.known()) || name == Name::default() {
            return None;
        }
        if lookup.kind != Kind::Data && ic.is_new() {
            // The cache is to hold more about that than what is known here.
            return None;
        }
        let found = Ic::follow(o, &lookup);
        if found.is_some() {
            ic.adopt(&lookup);
            if o.is_plain() {
                self.keep_near(o, &lookup, name);
            }
        }
        found
    }

    /// The setter that a store to `o.name` calls, if one to an object of this shape did before.
    #[inline]
    pub fn setter<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: Name) -> Option<JsObject<'scope>> {
        let shape = ic::addr(o.get());
        if o.get().props().is_dict() || !ic::readable(o) {
            return None;
        }
        let lookup = self.place(mc, shape, name.known(), || o.get().proto().map_or(0, |p| ic::addr(p.get()))).get();
        if (lookup.shape, lookup.name) != (shape, name.known()) || name == Name::default() || lookup.kind != Kind::Accessor {
            return None;
        }
        match Ic::holder_of(o, &lookup)?.get().props().slot(lookup.slot as usize) {
            Slot::Accessor { set, .. } => set,
            Slot::Data(_) => None,
        }
    }

    /// Keeps what `ic` was just filled with.
    pub fn keep(&self, a: &Scope<'_, '_>, ic: &Ic, name: Name) {
        let name = name.known();
        if let Some(lookup) = ic.lookup(name) {
            self.place(a.mc, lookup.shape, name, || lookup.chain[0]).set(lookup);
        }
    }

    /// The place of what is known about storing `name` in objects of `shape` whose prototype has the shape `above`, or 0 if there is none:
    /// a constructor that others extend fills objects of one shape with many prototypes.
    fn stored_place(&self, mc: &Mutation<'_>, shape: usize, name: u64, above: usize) -> &Cell<Stored> {
        self.renew(mc);
        // SAFETY: as in `renew`.
        let table = unsafe { &mut *self.stored.as_ptr() };
        let table = table.get_or_insert_with(|| (0..Self::STORED).map(|_| Cell::default()).collect::<Vec<_>>().into());
        &table[spread(shape ^ above.rotate_left(20), name, Self::STORED)]
    }

    /// What stores to `o` are known by, which has or had `shape`: without properties it is the prototype, as that says what shape the first one gives.
    #[inline]
    fn storing(shape: usize, o: JsObject<'_>) -> usize {
        if shape == ic::EMPTY { o.get().proto().map_or(shape, |p| p.as_ptr().addr()) } else { shape }
    }

    /// Does `o.name = v`, if that was done to an object of this shape before.
    #[inline]
    fn set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: Name, v: Value<'scope>) -> bool {
        let kind = Places::kind(&o.get());
        let Some(stored) = (name != Name::default()).then(|| self.store(mc, o, name.known(), v)).flatten() else { return false };
        if stored.to == 0 {
            self.keep_written(o, stored.slot as usize, name);
        } else if let Some(kind) = kind {
            self.keep_added(o, kind, stored.slot as usize, name, Places::NAME_WRITTEN);
        }
        true
    }

    /// Writes `v` to the property of `o` that `name` stands for, and says where, if that was done to an object of this shape before.
    #[inline]
    fn store<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: u64, v: Value<'scope>) -> Option<Stored> {
        let (shape, above) = (Self::storing(ic::addr(o.get()), o), o.get().proto().map_or(0, |p| ic::addr(p.get())));
        let stored = self.stored_place(mc, shape, name, above).get();
        ((stored.shape, stored.name, stored.chain[0]) == (shape, name, above) && Ic::store(mc, o, &stored, v)).then_some(stored)
    }

    /// As [`Self::set`], for an instruction with the cache `ic`, which finds out what comes to it, unless that holds nothing yet.
    #[inline]
    pub fn set_for<'scope>(&self, mc: &Mutation<'scope>, ic: &Ic, o: JsObject<'scope>, name: Name, v: Value<'scope>) -> bool {
        let shape = ic::addr(o.get());
        let done = !ic.is_new() && self.set(mc, o, name, v);
        if done {
            ic.meets_known(shape);
        }
        done
    }

    /// Keeps for machine code that an assignment to `name` has just written to `slot` of `o`, which was there before.
    pub fn keep_written(&self, o: JsObject<'_>, slot: usize, name: Name) {
        if let (true, Some(places), Some(tag)) = (o.is_plain(), self.places.get(), name.tag(Places::NAME_WRITTEN)) {
            places.keep(o, tag, 0, Some(slot));
        }
    }

    /// Keeps for machine code that instruction `pc` of the code at `code` found `v` to be what it wants, see [`Places::keep_fine`].
    pub fn keep_fine(&self, v: Value<'_>, code: usize, pc: u32) {
        if let (Some(v), Some(places), Some(tag)) = (v.as_object(), self.places.get(), Places::tag(code, pc)) {
            places.keep_fine(v, tag);
        }
    }

    /// Keeps for machine code that an instruction has just given `o` the property `name` in `slot`, see [`Places::keep_added`]: an assignment if `how` is
    /// [`Places::NAME_WRITTEN`], or a definition if it is [`Places::NAME_DEFINED`].
    pub fn keep_added(&self, o: JsObject<'_>, kind: usize, slot: usize, name: Name, how: u64) {
        if let (Some(places), Some(tag)) = (self.places.get(), name.tag(how)) {
            places.keep_added(o, tag, kind, slot);
        }
    }

    /// Keeps for [`Self::set`] what `ic` was just filled with by a store to `o`.
    pub fn keep_stored<'scope>(&self, mc: &Mutation<'scope>, ic: &Ic, o: JsObject<'scope>, name: Name) {
        self.keep_stored_as(mc, ic, o, name.known());
    }

    fn keep_stored_as<'scope>(&self, mc: &Mutation<'scope>, ic: &Ic, o: JsObject<'scope>, name: u64) {
        if let Some(mut stored) = ic.stored(o, name) {
            stored.shape = Self::storing(stored.shape, o);
            self.stored_place(mc, stored.shape, name, stored.chain[0]).set(stored);
        }
    }

    /// Where the property of `o` is that `key` names, if both were together here before, in an object of this shape. Keys are known by their
    /// addresses, like the names in code: those a page uses again and again are mostly the same strings.
    #[inline]
    fn keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>) -> Option<Lookup> {
        let (ValueKind::Object(o), ValueKind::String(key)) = (o.kind(), key.kind()) else { return None };
        let shape = o.get().props().shape_id()?;
        // `arguments` may have the values elsewhere.
        if !o.has_ordinary_properties() && !o.is_array() {
            return None;
        }
        let name = key.as_ptr().addr() as u64;
        let place = self.place(a.mc, shape, name, || 0);
        let mut lookup = place.get();
        if (lookup.shape, lookup.name) != (shape, name) {
            // Many come only once, so the first time leaves just a mark, and not over one that was found.
            let second = &self.keyed.0[spread(shape, name, Keyed::SIZE)];
            if second.get() != (shape, name) && lookup.depth != Self::MARK && lookup.shape != 0 {
                second.set((shape, name));
                return None;
            }
            lookup = Lookup { shape, name, depth: Self::MARK, ..Lookup::default() };
            if second.get() != (shape, name) {
                place.set(lookup);
                return None;
            }
            second.set((0, 0));
        }
        if lookup.depth == Self::MARK {
            let ic = Ic::default();
            ic.fill_get(a.mc, o, &key);
            let found = ic.lookup(name).filter(|found| found.shape == shape)?;
            place.set(found);
            return Some(found);
        }
        Some(lookup)
    }

    /// `o[key]`, if it is known where that is.
    #[inline]
    pub fn get_keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>) -> Option<Found<'scope>> {
        let mut key = key;
        if let ValueKind::Number(x) = key.kind() {
            let o = o.as_object()?;
            if Places::key_tag(key).is_some() {
                return if o.lacks_element(key) { Some(Found::Value(Value::Undefined)) } else { self.get_numbered(o, key).map(Found::Value) };
            }
            if !o.has_ordinary_properties() {
                return None;
            }
            key = a.number_string(x).into();
        }
        let key = a.primitive_text(key).map_or(key, Value::String);
        let found = self.keyed(a, o, key)?;
        let o = o.as_object()?;
        let value = match Ic::follow(o, &found)? {
            Found::Value(v) => v,
            getter @ Found::Getter(_) => return Some(getter),
        };
        if let (true, Some(places), Some(tag)) = (o.has_ordinary_properties(), self.places.get(), Places::key_tag(key)) {
            places.keep(o, tag, usize::from(found.depth), (found.kind != Kind::Absent).then_some(found.slot as usize));
        }
        Some(Found::Value(value))
    }

    /// The private field of `o` that `key` is the name of, if it has that. Machine code finds it from now on.
    #[inline]
    pub fn private<'scope>(&self, o: Value<'scope>, key: Value<'scope>) -> Option<Value<'scope>> {
        let (o, key) = (o.as_object()?, Scope::private_key(key)?);
        let known = self.places.get().map(|places| (places, Places::private_tag(key)));
        if let Some(found) = known.and_then(|(places, tag)| places.find(o, tag)) {
            return Some(found);
        }
        if let Some(slot) = Scope::private_slot(o, key) {
            if let Some((places, tag)) = known {
                places.keep(o, tag, 0, Some(slot));
            }
            return o.get().props().read_data(slot);
        }
        o.private_field(key)
    }

    /// Changes the private field of `o` that `key` is the name of, if it has that. Machine code finds it from now on.
    #[inline]
    pub fn set_private<'scope>(&self, mc: &Mutation<'scope>, o: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> bool {
        let (Some(o), Some(key)) = (o.as_object(), Scope::private_key(key)) else { return false };
        let Some(slot) = Scope::private_slot(o, key) else { return o.set_private_field(mc, key, v) };
        if let Some(places) = self.places.get() {
            places.keep(o, Places::private_tag(key) ^ Places::WRITTEN_KEY, 0, Some(slot));
        }
        o.get().props().write_data(mc, slot, v)
    }

    /// Gives `o` the private field that `key` is the name of, if it can have it among its properties and lacks it. Machine code does so from now on.
    pub fn add_private<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> bool {
        let (Some(o), Some(key)) = (o.as_object(), Scope::private_key(key)) else { return false };
        let kind = Places::kind(&o.get());
        let Some(slot) = a.add_private_field(o, key, v) else { return false };
        if let (Some(kind), Some(places)) = (kind, self.places.get()) {
            places.keep_added(o, Places::private_tag(key) ^ Places::DEFINED_KEY, kind, slot);
        }
        true
    }

    /// The property of `o` itself, no array, with a whole number for a name.
    fn get_numbered<'scope>(&self, o: JsObject<'scope>, key: Value<'scope>) -> Option<Value<'scope>> {
        let (places, tag, slot) = self.numbered(o, key)?;
        let v = o.get().props().read_data(slot)?;
        places.keep(o, tag, 0, Some(slot));
        Some(v)
    }

    /// Where that is, and its tag for the places.
    fn numbered(&self, o: JsObject<'_>, key: Value<'_>) -> Option<(&Places, u64, usize)> {
        let (places, tag, d) = (self.places.get()?, Places::key_tag(key)?, o.get());
        if !d.has_ordinary_properties() || d.props().is_dict() {
            return None;
        }
        let slot = d.props().position(IndexText::new(tag as u32).as_str())?;
        Some((places, tag, slot))
    }

    /// `key in o`, if it is known where that is.
    #[inline]
    pub fn has_keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>) -> Option<bool> {
        let found = self.keyed(a, o, key)?;
        Ic::follow(o.as_object()?, &found).map(|_| found.kind != Kind::Absent)
    }

    /// Whether `o` is known to have a property `key` of its own, which machine code finds then.
    #[inline]
    pub fn has_own<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>) -> bool {
        let Some(found) = self.keyed(a, o, key).filter(|found| found.depth == 0 && found.kind != Kind::Absent) else { return false };
        if let (Some(o), Some(places), Some(tag)) = (o.as_object().filter(|o| o.has_ordinary_properties()), self.places.get(), Places::key_tag(key)) {
            places.keep(o, tag, 0, Some(found.slot as usize));
        }
        true
    }

    /// Whether `o` has a property `key` of its own, if that is known. Machine code knows it then too.
    pub fn owns<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>) -> Option<bool> {
        let found = self.keyed(a, o, key)?;
        let has = found.depth == 0 && found.kind != Kind::Absent;
        let object = o.as_object().filter(|o| has || o.has_ordinary_properties() && !o.is_callable() && o.elements().is_empty())?;
        if let (true, Some(places), Some(tag)) = (object.has_ordinary_properties(), self.places.get(), Places::key_tag(key)) {
            // What is above it is looked at, as that is kept too.
            if has || matches!(Ic::follow(object, &found), Some(Found::Value(_))) {
                places.keep(object, tag, usize::from(found.depth), (found.kind != Kind::Absent).then_some(found.slot as usize));
            }
        }
        Some(has)
    }

    /// Does `o[key] = v` for a `key` with the address `name` that `o` lacks, if objects of its shape got it before.
    #[inline]
    fn store_keyed<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: u64, key: Value<'scope>, v: Value<'scope>) -> bool {
        let kind = Places::kind(&o.get());
        let Some(stored) = self.store(mc, o, name, v) else { return false };
        if let (true, Some(kind), Some(places), Some(tag)) = (stored.to != 0, kind, self.places.get(), Places::key_tag(key)) {
            places.keep_added(o, tag ^ Places::WRITTEN_KEY, kind, stored.slot as usize);
        }
        true
    }

    /// What an object is like before `o[key] = v` that [`Self::set_keyed`] did not know, if that is worth keeping: the key came to objects of this shape
    /// before, and they have no such property.
    pub fn before_keyed(&self, a: &Scope<'_, '_>, o: Value<'_>, key: Value<'_>) -> Option<(ic::Before, u64)> {
        let (ValueKind::Object(object), ValueKind::String(name)) = (o.kind(), key.kind()) else { return None };
        let name = name.as_ptr().addr() as u64;
        let Some(shape) = object.get().props().shape_id() else {
            // One without properties lacks each key, and no lookup left a mark.
            if ic::addr(object.get()) != ic::EMPTY || !object.is_plain() {
                return None;
            }
            self.renew(a.mc);
            let of = Self::storing(ic::EMPTY, object);
            let came = self.keyed.0[spread(of, name, Keyed::SIZE)].replace((of, name)) == (of, name);
            return came.then(|| (ic::Before::from(object), a.mc.generation()));
        };
        let found = self.place(a.mc, shape, name, || 0).get();
        let absent = (found.shape, found.name) == (shape, name) && found.depth != Self::MARK && (found.kind == Kind::Absent || found.depth > 0);
        (absent && object.is_plain()).then(|| (ic::Before::from(object), a.mc.generation()))
    }

    /// Keeps for [`Self::set_keyed`] that `o[key]` has just been written, which was as `before` says.
    pub fn keep_keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>, (before, generation): (ic::Before, u64)) {
        // Shapes are known by their addresses.
        if let (ValueKind::Object(o), ValueKind::String(key)) = (o.kind(), key.kind())
            && a.mc.generation() == generation
        {
            let ic = Ic::default();
            ic.fill_set(a.mc, o, &key, before, true);
            self.keep_stored_as(a.mc, &ic, o, key.as_ptr().addr() as u64);
        }
    }

    /// Does `o[key] = v`, if that is known to be a property of `o` itself, or a new one that others of its shape got before.
    #[inline]
    pub fn set_keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> bool {
        let Some(object) = o.as_object() else { return false };
        let slot = if let ValueKind::Number(_) = key.kind() {
            self.numbered(object, key).map(|(.., slot)| slot)
        } else {
            let key = a.primitive_text(key).map_or(key, Value::String);
            if let (true, ValueKind::String(name)) = (ic::addr(object.get()) == ic::EMPTY, key.kind()) {
                return self.store_keyed(a.mc, object, name.as_ptr().addr() as u64, key, v);
            }
            let found = self.keyed(a, o, key);
            if let (Some(found), ValueKind::String(name)) = (found, key.kind())
                && (found.depth > 0 || found.kind == Kind::Absent)
            {
                return self.store_keyed(a.mc, object, name.as_ptr().addr() as u64, key, v);
            }
            found.filter(|found| found.depth == 0 && found.kind == Kind::Data).map(|found| found.slot as usize)
        };
        let Some(slot) = slot.filter(|&slot| object.get().props().attrs(slot).writable() && object.get().props().write_data(a.mc, slot, v)) else { return false };
        if let (true, Some(places), Some(tag)) = (object.has_ordinary_properties(), self.places.get(), Places::key_tag(key)) {
            places.keep(object, tag ^ Places::WRITTEN_KEY, 0, Some(slot));
        }
        true
    }
}
