//! Where the named properties of objects of many shapes are, for the instructions whose own cache ([`crate::ic::Ic`]) holds one.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use j8framework::{IndexText, JsObject, Mutation, Places, Scope, Slot, Value, ValueKind, Walk};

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
}

/// What a getter that always gives the same gave for an object.
#[derive(Clone, Copy, Default)]
struct Constant {
    object: usize,
    getter: usize,
    value: u64,
}

struct Dicts([Cell<(usize, u32)>; Self::SIZE]);

impl Dicts {
    const SIZE: usize = 1 << 8;
}

impl Default for Dicts {
    fn default() -> Self {
        Self([const { Cell::new((0, 0)) }; Self::SIZE])
    }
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

/// A table with a place for each lookup, which the last one there has. Addresses are only good until a collection, so it starts anew after each.
#[derive(Default)]
pub struct Lookups {
    table: Cell<Option<Box<[Cell<Lookup>]>>>,
    /// Made when machine code first runs.
    places: OnceCell<Box<Places>>,
    names: RefCell<BTreeMap<Box<str>, Name>>,
    /// The last of the names.
    last: Cell<u32>,
    stored: Cell<Option<Box<[Cell<Stored>]>>>,
    constants: [Cell<Constant>; Self::CONSTANTS],
    /// Dictionaries by address, and how often each was read since there was another in its place.
    dicts: Dicts,
    keyed: Keyed,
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
    const MOST: usize = 256;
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
    #[cold]
    pub fn name(&self, name: &str) -> Name {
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
            self.dicts.0.iter().for_each(|place| place.set((0, 0)));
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

    /// The property of `o` was looked up without a cache, as those know only shapes. A dictionary that this happens to as often as it has properties
    /// gets a shape, which costs about as much as that did.
    pub fn note_slow<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) {
        let d = o.get();
        if !d.props().is_dict() || !d.has_ordinary_properties() || d.props().len() > Self::MOST {
            return;
        }
        self.renew(mc);
        let at = o.as_ptr().addr();
        let place = &self.dicts.0[spread(at, 0, Dicts::SIZE)];
        let count = if place.get().0 == at { place.get().1 + 1 } else { 1 };
        place.set((at, count));
        if count as usize > d.props().len() {
            place.set((0, 0));
            d.settle_alone(mc);
        }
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

    /// Has machine code find property `text`, whose number is `name`, by itself in all objects of the shape of `o`, if it can.
    pub fn share(&self, o: JsObject<'_>, name: Name, text: &str) {
        if let Some(places) = self.places.get() {
            places.shared.look(o, name.0, text);
        }
    }

    /// Keeps `found`, a lookup of `name` in `o`, for [`Self::near`].
    fn keep_near(&self, o: JsObject<'_>, found: &Lookup, name: Name) {
        if let (Some(places), Some(tag)) = (self.places.get(), name.tag(Places::NAME_READ)) {
            places.keep(o, tag, usize::from(found.depth), (found.kind != Kind::Absent).then_some(found.slot as usize));
        }
    }

    /// The property `length` of the ordinary object `o`, if it or a prototype near it has one that is a value, and there are only ordinary objects up to that:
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
            holder = d.proto()?;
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
        let (shape, above) = (Self::storing(ic::addr(o.get()), o), o.get().proto().map_or(0, |p| ic::addr(p.get())));
        let stored = self.stored_place(mc, shape, name.known(), above).get();
        let kind = Places::kind(&o.get());
        let done = name != Name::default() && (stored.shape, stored.name, stored.chain[0]) == (shape, name.known(), above) && Ic::store(mc, o, &stored, v);
        if done && stored.to == 0 {
            self.keep_written(o, stored.slot as usize, name);
        } else if done && let Some(kind) = kind {
            self.keep_added(o, kind, stored.slot as usize, name, Places::NAME_WRITTEN);
        }
        done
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
        let name = name.known();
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

    /// Does `o[key] = v`, if that is known to be a property of `o` itself.
    #[inline]
    pub fn set_keyed<'scope>(&self, a: &Scope<'scope, '_>, o: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> bool {
        let Some(object) = o.as_object() else { return false };
        let slot = if let ValueKind::Number(_) = key.kind() {
            self.numbered(object, key).map(|(.., slot)| slot)
        } else {
            let key = a.primitive_text(key).map_or(key, Value::String);
            self.keyed(a, o, key).filter(|found| found.depth == 0 && found.kind == Kind::Data).map(|found| found.slot as usize)
        };
        let Some(slot) = slot.filter(|&slot| object.get().props().attrs(slot).writable() && object.get().props().write_data(a.mc, slot, v)) else { return false };
        if let (true, Some(places), Some(tag)) = (object.has_ordinary_properties(), self.places.get(), Places::key_tag(key)) {
            places.keep(object, tag ^ Places::WRITTEN_KEY, 0, Some(slot));
        }
        true
    }
}
