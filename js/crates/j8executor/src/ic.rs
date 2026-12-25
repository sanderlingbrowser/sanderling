use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell};

use j8bytecode::Kept;
use j8framework::{Accessor, Code, Current, FuncId, JsObject, Mutation, Object, ObjectKind, Places, Reads, ResolvedBinding, Scope, ShapeKey, Slot, Trace, Tracer, Value, ValueBits, ValueCell, ValueKind};

use crate::Relied;
use crate::lookups::{Found, Kind, Lookup, Lookups, Stored};
use crate::machine::{Gives, Hint};

/// The object has no shape, as it has no properties.
pub(crate) const EMPTY: usize = 1;

/// The object has no shape, as its properties are in a dictionary.
const DICT: usize = 2;

/// The shape with this address, as [`addr`] gives it. An address in a cache is also what keeps the shape alive.
fn key(addr: usize) -> Option<ShapeKey> {
    // SAFETY: any other address is that of a shape, which the cache keeps by it.
    (addr > DICT).then(|| unsafe { ShapeKey::from_id(addr) })
}

const _: () = assert!(size_of::<OnceCell<Kept<Far>>>() == size_of::<usize>());

const _: () = assert!(core::mem::offset_of!(Ic, slot) + 4 == core::mem::offset_of!(Ic, depth) && core::mem::offset_of!(Ic, full) == core::mem::offset_of!(Ic, slot) + 7);

/// How far up the prototypes a property may be. That of `addEventListener` is the fifth from an element, and what an element does not have is
/// not in the sixth either.
pub const DEPTH: usize = 6;

pub fn addr(d: &Object<'_>) -> usize {
    debug_assert!(d.fits_shape(), "a shape of objects with another prototype, or that are plain");
    d.props().shape_id().unwrap_or_else(|| if d.props().is_dict() { DICT } else { EMPTY })
}

/// Whether properties of `o` with names a cache takes are where those of an ordinary object are: other names may be elements of a typed array.
#[inline]
pub(crate) fn readable(o: JsObject<'_>) -> bool {
    o.get().is_plain() || matches!(o.borrow().kind, ObjectKind::TypedArray(..))
}

fn plain(d: &Object<'_>) -> bool {
    d.is_plain() && !d.props().is_dict()
}

#[derive(Clone, Copy)]
pub struct Before {
    shape: usize,
    len: usize,
    plain: bool,
}

impl From<JsObject<'_>> for Before {
    fn from(o: JsObject<'_>) -> Self {
        let d = o.get();
        Self { shape: addr(d), len: d.props().len(), plain: plain(d) }
    }
}

/// Machine code reads `shape`, and the eight bytes from `slot` on as one number: see [`Ic::place`].
#[derive(Default)]
#[repr(C)]
pub struct Ic {
    shape: Cell<usize>,
    slot: Cell<u32>,
    depth: Cell<u8>,
    adds: Cell<bool>,
    string_kind: Cell<u8>,
    /// Whether `shape` is one.
    full: Cell<bool>,
    /// Most instructions only ever find properties of the object itself, or never run.
    far: OnceCell<Kept<Far>>,
}

/// What a cache needs for more than the data property of an object.
#[derive(Default)]
#[repr(C)]
struct Far {
    /// The shape of the receiver, if an accessor was found. Then the `shape` of the cache is 0.
    accessor: Cell<usize>,
    /// What that reads, if it was a getter that machine code knows or that only gives something.
    reads: Cell<Reads>,
    /// What that gives, as [`Ic::given`] says it, if it is a function of a script that machine code need not call, and then the number of its [`Code`].
    given: Cell<u64>,
    code: Cell<usize>,
    /// The function that the getter is, plus 1, if it was called.
    called: Cell<usize>,
    /// How often an accessor was found, up to [`MANY`], also after others.
    accessors: Cell<u8>,
    /// The instruction writes: what counts of the accessor is the setter.
    sets: Cell<bool>,
    /// The shapes of the prototypes up to the one with the property. For an export these are not shapes, but what [`Ic::keep_export`] says.
    chain: [Cell<usize>; DEPTH],
    /// The shape after the property was added, and what that comes from: see [`j8framework::Root`].
    to: Cell<usize>,
    root: Cell<usize>,
    /// The shape of the receiver, if there was no property with the name. Then the `shape` of the cache is 0 and `depth` says how many prototypes there were.
    absent: Cell<usize>,
    /// The shape of the receiver before the cache was filled anew, and whether it ever was another then. Only to compare with: it may be gone.
    last: Cell<usize>,
    varied: Cell<bool>,
    /// What was found in objects of other shapes than the last one, up to [`CASES`] and one more.
    others: core::cell::RefCell<Vec<Met>>,
}

/// What an instruction found in objects of one shape, with what [`Far`] says of the getter if there was one.
#[derive(Clone, Copy)]
struct Met {
    found: Lookup,
    given: u64,
    code: usize,
}

/// The most shapes that machine code tells apart for one instruction.
const CASES: usize = 6;

/// What a property instruction finds in objects of one of several shapes. The function keeps what is named here, as for [`Shapes`].
#[derive(Clone, Debug)]
pub struct Case {
    pub own: usize,
    /// As [`Shapes::plain`].
    pub plain: bool,
    pub what: What,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// Property `slot` of the object itself; the others are as in [`Shapes`].
    Own { slot: usize, data: bool, leaf: bool },
    /// The value at the place that [`Reaches`] has.
    Above { reach: usize, data: bool },
    /// Nothing, as long as [`Reaches`] does not have 0.
    Absent { reach: usize },
    /// What a getter gives that has no 0 there: see [`Gives`] and [`Shapes::given`].
    Given { reach: usize, gives: Gives, given: bool },
}

/// What a property instruction found, by shapes that the function it is in keeps for as long as its machine code may run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shapes {
    /// Of the receiver.
    pub own: usize,
    /// Whether objects of that shape are plain ones. Typed arrays with properties have shapes too.
    pub plain: bool,
    /// Of its prototypes up to the one with the property, or of all if a store added it.
    pub chain: Vec<usize>,
    /// After a store added the property, or 0.
    pub to: usize,
    /// Whether what is there is data in all objects of the shape, and nothing that is made only when somebody asks for it.
    pub data: bool,
    /// Whether the properties that are not in the object itself are in one piece.
    pub leaf: bool,
    /// The number of the [`Code`] of the getter that [`Hint::Given`] is about, or 0.
    pub code: usize,
    /// If the property is a prototype's: its place among what the function keeps in [`Reaches`], else 0.
    pub reach: usize,
    /// If that is a native function that has a quick way: the place of the function among them, else 0.
    pub quick: usize,
    /// What that function only looks up, if the call was always one that does.
    pub asks: Option<j8framework::Asks>,
    /// Of [`Gives::Own`]: whether that is always data, and those that are not in the object itself are in one piece.
    pub given: bool,
}

/// What machine code wants of a property of a prototype.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Where the value is.
    Place,
    /// The getter, as a value.
    Getter,
    /// The setter, as a value.
    Setter,
    /// The native function with a quick way that is there, as a value, if it is one that only looks up this.
    Quick(Option<j8framework::Asks>),
    /// Whether there is still none in all of them.
    Absent,
    /// Whether the getter is of the [`Code`] with this number and still does that; then where what it reads is, if that is in a context.
    Given(usize, Gives),
}

/// A property that objects of the shape `own` find in a prototype: which one is known by the shape, as all with it have the same.
pub(crate) struct Reach {
    own: usize,
    chain: Vec<usize>,
    slot: usize,
    want: Want,
}

impl Reach {
    /// What there is instead of the property if it is no longer there. No value that a script can see is like it.
    const NOTHING: u64 = ValueBits::NOTHING;

    fn find(&self, mc: &Mutation<'_>) -> Option<usize> {
        // SAFETY: the function whose machine code this is for keeps the shapes.
        let mut proto = unsafe { ShapeKey::from_id(self.own).shape() }.proto(mc)?;
        let mut holder = None;
        for &shape in &self.chain {
            let p = proto?;
            let d = p.get();
            // Whatever it is now, it is to be known when that changes.
            d.watch();
            if addr(d) != shape || !plain(d) {
                return None;
            }
            proto = d.proto();
            holder = Some(d);
        }
        if self.want == Want::Absent {
            return proto.is_none().then_some(1);
        }
        let props = holder?.props();
        let getter = || match props.slot(self.slot) {
            Slot::Accessor { get, .. } => get,
            Slot::Data(_) => None,
        };
        let setter = || match props.slot(self.slot) {
            Slot::Accessor { set, .. } => set,
            Slot::Data(_) => None,
        };
        match self.want {
            Want::Place => props.place(self.slot).map(|place| place.expose_provenance()),
            Want::Absent => None,
            Want::Quick(asks) => {
                let v = props.read_data(self.slot)?;
                v.as_object()?.native().filter(|native| native.quick.is_some() && asks.is_none_or(|asks| native.asks == asks))?;
                usize::try_from(v.bits()).ok()
            }
            Want::Getter => usize::try_from(Value::from(getter()?).bits()).ok(),
            Want::Setter => usize::try_from(Value::from(setter()?).bits()).ok(),
            Want::Given(code, gives) => {
                let closure = getter()?.closure().filter(|closure| closure.code.is_some_and(|c| c.id() == code))?;
                let Gives::Context { up, slot } = gives else { return Some(1) };
                let mut env = closure.env?;
                for _ in 0..up {
                    env = env.get().parent?;
                }
                Some(env.get().place(usize::from(slot)).expose_provenance())
            }
        }
    }

    fn nothing(&self) -> usize {
        static NOTHING: u64 = Reach::NOTHING;
        match self.want {
            Want::Place => (&raw const NOTHING).expose_provenance(),
            Want::Getter | Want::Setter | Want::Quick(_) => usize::try_from(Self::NOTHING).unwrap_or(0),
            Want::Absent | Want::Given(..) => 0,
        }
    }
}

/// Where the properties of prototypes are that the machine code of a function is for, as long as its first word is not 0.
pub struct Reaches {
    /// Whether it is up to date, see [`Current`], where this is, and then one word for each.
    table: Box<[Cell<usize>]>,
    all: Vec<Reach>,
}

impl Reaches {
    /// Where the words begin.
    pub const FIRST: usize = 2;
    /// What a place says if there is none.
    pub const NOTHING: u64 = Reach::NOTHING;

    pub(crate) fn new(all: Vec<Reach>) -> Box<Self> {
        let table = (0..Self::FIRST + all.len()).map(|_| Cell::new(0)).collect();
        let made = Box::new(Self { table, all });
        made.table[1].set((&raw const *made).expose_provenance());
        made
    }

    pub(crate) fn address(&self) -> usize {
        self.table.as_ptr().expose_provenance()
    }

    /// Looks for all of them again.
    ///
    /// # Safety
    /// `table` is the [`Self::address`] of one that is there.
    pub(crate) unsafe fn renew(mc: &Mutation<'_>, table: usize) {
        // SAFETY: the caller's; the second word was set when it was made, and it did not move.
        let this = unsafe { &*core::ptr::with_exposed_provenance::<Self>((*core::ptr::with_exposed_provenance::<Cell<usize>>(table).add(1)).get()) };
        for (to, reach) in this.table[Self::FIRST..].iter().zip(&this.all) {
            to.set(reach.find(mc).unwrap_or_else(|| reach.nothing()));
        }
        // SAFETY: the table stays where it is until this goes.
        unsafe { Current::keep(&this.table[0]) };
    }
}

impl Drop for Reaches {
    fn drop(&mut self) {
        Current::forget(&self.table[0]);
    }
}

/// So many accessors in objects of different shapes make it likely that there will be more.
const MANY: u8 = 3;

const STRING_LENGTH: u8 = 1;

const STRING_PROTO: u8 = 2;

/// The object stood for a module, and `slot` says which of its exports has the name.
const EXPORT: u8 = 3;

impl Ic {
    pub const SHAPE_OFFSET: usize = core::mem::offset_of!(Self, shape);
    pub const SLOT_OFFSET: usize = core::mem::offset_of!(Self, slot);

    /// The number at `slot` if the last property was found so many prototypes above an object, or a string if `text`, and is only read or written.
    pub const fn place(slot: u32, above: u8, text: bool) -> u64 {
        const fn at(field: usize, value: u8) -> u64 {
            (value as u64) << (8 * (field - core::mem::offset_of!(Ic, slot)))
        }
        let kind = if text { STRING_PROTO } else { 0 };
        slot as u64 | at(core::mem::offset_of!(Self, depth), above) | at(core::mem::offset_of!(Self, string_kind), kind) | at(core::mem::offset_of!(Self, full), 1)
    }

    /// The number at `slot` if the last store added property `slot` to an object, or [`Hint::Adds`].
    pub const fn place_of_new(slot: u32, depth: u8) -> u64 {
        Self::place(slot, depth, false) | 1 << (8 * (core::mem::offset_of!(Self, adds) - core::mem::offset_of!(Self, slot)))
    }

    fn set_shape(&self, shape: usize) {
        self.shape.set(shape);
        self.full.set(shape != 0);
    }

    /// See [`Far`].
    pub const FAR_OFFSET: usize = core::mem::offset_of!(Self, far);
    pub const CHAIN_OFFSET: usize = core::mem::offset_of!(Far, chain);
    pub const ACCESSOR_OFFSET: usize = core::mem::offset_of!(Far, accessor);
    pub const GIVEN_OFFSET: usize = core::mem::offset_of!(Far, given);
    pub const CODE_OFFSET: usize = core::mem::offset_of!(Far, code);
    pub const TO_OFFSET: usize = core::mem::offset_of!(Far, to);
    pub const ROOT_OFFSET: usize = core::mem::offset_of!(Far, root);

    /// One number for all that machine code has in it of [`Hint::Given`].
    pub const fn given(above: u8, slot: u16, gives: Gives) -> u64 {
        let (kind, up, place) = match gives {
            Gives::Own { slot } => (1, 0, slot),
            Gives::Context { up, slot } => (2, up, slot),
        };
        kind << 48 | (above as u64) << 40 | (up as u64) << 32 | (slot as u64) << 16 | place as u64
    }

    fn gives(&self) -> Option<Hint> {
        Self::gives_of(self.far.get()?.given.get())
    }

    fn gives_of(given: u64) -> Option<Hint> {
        let [_, kind, above, up, slot @ .., p, q] = given.to_be_bytes();
        let place = u16::from_be_bytes([p, q]);
        let gives = match kind {
            1 => Gives::Own { slot: place },
            2 => Gives::Context { up, slot: place },
            _ => return None,
        };
        Some(Hint::Given { above, slot: u16::from_be_bytes(slot), gives })
    }

    /// What machine code is to look for first.
    pub fn hint(&self) -> Hint {
        if self.exported().is_some() {
            return Hint::Export;
        }
        if self.far.get().is_some_and(|far| far.accessor.get() != 0) {
            return match self.far.get().map_or(Reads::Nothing, |far| far.reads.get()) {
                Reads::Nothing => Hint::Accessor { above: self.depth.get(), slot: self.slot.get() },
                Reads::TypedArrayLength => Hint::Length,
                Reads::Given => self.gives().unwrap_or(Hint::Reads),
                _ => Hint::Reads,
            };
        }
        if self.far.get().is_some_and(|far| far.accessors.get() == MANY) {
            return Hint::Accessor { above: u8::MAX, slot: 0 };
        }
        let slot = self.slot.get();
        if self.shape.get() > DICT && self.string_kind.get() == STRING_PROTO && self.depth.get() == 0 {
            return Hint::Text { slot };
        }
        if self.shape.get() != 0 && self.adds.get() {
            return Hint::Adds { depth: self.depth.get(), slot, bare: self.shape.get() == EMPTY };
        }
        if self.shape.get() == 0 || self.adds.get() || self.string_kind.get() != 0 {
            return Hint::None;
        }
        Hint::Found { above: self.depth.get(), slot, bare: self.shape.get() == EMPTY }
    }

    /// Whether `o` has a property of its own for `name` where others are too: no object of its shape has something special in place of that.
    fn has_own(d: &Object<'_>, name: &str) -> bool {
        name == "length" && d.is_plain() && !d.props().is_dict() && d.props().position(name).is_some()
    }

    fn name_ok(name: &str) -> bool {
        name != "length" && name != "NaN" && name != "Infinity" && !name.starts_with(|c: char| c.is_ascii_digit() || c == '-')
    }

    fn far(&self) -> &Far {
        self.far.get_or_init(Kept::default)
    }

    /// The shapes of the prototypes down to the one with the property.
    #[inline]
    fn chain(&self, depth: usize) -> &[Cell<usize>] {
        self.far.get().map_or(&[], |far| &far.chain[..depth])
    }

    /// What machine code can go by without looking at the cache again, if there were only objects of one shape. What it has to do with is added
    /// to `kept`, by which the caller keeps it.
    /// `calls`: the instruction calls what it finds, and that always was a method which only looks this up, if that is given.
    pub fn shapes(&self, kept: &mut Relied, calls: Option<Option<j8framework::Asks>>) -> Option<Shapes> {
        let far = self.far.get();
        if self.string_kind.get() != 0 || far.is_some_and(|far| far.varied.get()) {
            return None;
        }
        let accessor = far.map_or(0, |far| far.accessor.get());
        let adds = accessor == 0 && self.adds.get();
        let own = if accessor == 0 { self.shape.get() } else { accessor };
        let depth = usize::from(self.depth.get());
        let chain: Vec<usize> = if depth <= DEPTH { self.chain(depth).iter().map(Cell::get).collect() } else { return None };
        let to = if adds { far?.to.get() } else { 0 };
        let used: Vec<ShapeKey> = core::iter::once(own).chain(chain.iter().copied()).chain(adds.then_some(to)).map(key).collect::<Option<_>>()?;
        if chain.len() != depth {
            return None;
        }
        let (mut data, mut leaf) = (false, false);
        if !adds {
            // SAFETY: the cache keeps it.
            let holder = unsafe { used[depth].shape() };
            let slot = self.slot.get() as usize;
            if slot >= holder.len() {
                return None;
            }
            data = Self::always_data(holder, slot);
            leaf = holder.len() <= j8framework::Layout::INLINE_PROPS + j8framework::Layout::LEAF_CELLS;
        }
        let code = far.map_or(0, |far| far.code.get());
        // SAFETY: the cache keeps it.
        let receiver = unsafe { used[0].shape() };
        let mut given = false;
        let (mut reach, mut quick) = (0, 0);
        if !adds {
            let want = match self.hint() {
                Hint::Found { .. } => Some(Want::Place),
                Hint::Accessor { .. } if far.is_some_and(|far| far.sets.get()) => Some(Want::Setter),
                Hint::Accessor { .. } => Some(Want::Getter),
                Hint::Given { gives, .. } => {
                    if let Gives::Own { slot } = gives {
                        let slot = usize::from(slot);
                        given = slot < receiver.len().min(j8framework::Layout::INLINE_PROPS + j8framework::Layout::LEAF_CELLS) && Self::always_data(receiver, slot);
                    }
                    Some(Want::Given(code, gives))
                }
                _ => None,
            };
            if let Some(want) = want.filter(|_| depth > 0 && receiver.has_proto()) {
                kept.reaches.push(Reach { own, chain: chain.clone(), slot: self.slot.get() as usize, want });
                reach = Reaches::FIRST + kept.reaches.len() - 1;
                if want == Want::Place && let Some(asks) = calls {
                    kept.reaches.push(Reach { own, chain: chain.clone(), slot: self.slot.get() as usize, want: Want::Quick(asks) });
                    quick = reach + 1;
                }
            }
        }
        kept.shapes.extend(used);
        if code != 0 {
            // SAFETY: the cache keeps it.
            kept.codes.push(unsafe { Code::from_id(code) });
        }
        Some(Shapes { own, plain: receiver.is_of_plain(), chain, to, data, leaf, code, reach, quick, asks: calls.flatten(), given })
    }

    /// Whether property `slot` is a value in all objects of the shape, never an accessor or one that is made only when somebody asks for it.
    fn always_data(shape: &j8framework::Shape<'_>, slot: usize) -> bool {
        shape.attrs(slot).writable() && !j8framework::Lazy::possible(shape.key(slot))
    }

    /// Notes that the instruction met an object of the shape `now`.
    fn meets(&self, now: usize) {
        if let Some(far) = self.far.get()
            && far.last.get() != 0
            && far.last.get() != now
        {
            far.varied.set(true);
        }
    }

    /// What it is about now.
    fn met(&self) -> Option<Met> {
        let found = self.lookup(0)?;
        let accessor = self.far.get().filter(|_| found.kind == Kind::Accessor);
        Some(Met { found, given: accessor.map_or(0, |far| far.given.get()), code: accessor.map_or(0, |far| far.code.get()) })
    }

    /// Notes what is about to be replaced by something else, or comes instead of that.
    fn remember(&self, met: Met) {
        let mut others = self.far().others.borrow_mut();
        if let Some(other) = others.iter_mut().find(|other| other.found.shape == met.found.shape) {
            *other = met;
        } else if others.len() <= CASES {
            others.push(met);
        }
    }

    /// Whether objects of more shapes came to the instruction than machine code tells apart: the last one says little about the next.
    pub fn is_varied(&self) -> bool {
        self.far.get().is_some_and(|far| far.others.borrow().len() > CASES)
    }

    /// What machine code is to look for if objects of a few shapes came to the instruction, each a case of its own. As for [`Self::shapes`].
    pub fn cases(&self, kept: &mut Relied) -> Vec<Case> {
        let Some(far) = self.far.get() else { return Vec::new() };
        let mut all = far.others.borrow().clone();
        if let Some(now) = self.met() {
            all.retain(|met| met.found.shape != now.found.shape);
            all.push(now);
        }
        if all.len() > CASES {
            return Vec::new();
        }
        all.iter().filter_map(|met| Self::case(met, kept)).collect()
    }

    fn case(met: &Met, kept: &mut Relied) -> Option<Case> {
        const LEAF: usize = j8framework::Layout::INLINE_PROPS + j8framework::Layout::LEAF_CELLS;
        let Met { found, given, code } = *met;
        let own = found.shape;
        let chain = found.chain[..usize::from(found.depth)].to_vec();
        let used: Vec<ShapeKey> = core::iter::once(own).chain(chain.iter().copied()).map(key).collect::<Option<_>>()?;
        // SAFETY: the cache keeps them.
        let (receiver, holder) = unsafe { (used[0].shape(), used[used.len() - 1].shape()) };
        let slot = found.slot as usize;
        if found.kind != Kind::Absent && slot >= holder.len() {
            return None;
        }
        let mut reach = |want| {
            (!chain.is_empty() && receiver.has_proto()).then(|| {
                kept.reaches.push(Reach { own, chain: chain.clone(), slot, want });
                Reaches::FIRST + kept.reaches.len() - 1
            })
        };
        let what = match found.kind {
            Kind::Data if found.depth == 0 => What::Own { slot, data: Self::always_data(receiver, slot), leaf: receiver.len() <= LEAF },
            Kind::Data => What::Above { reach: reach(Want::Place)?, data: Self::always_data(holder, slot) },
            Kind::Absent => What::Absent { reach: reach(Want::Absent)? },
            Kind::Accessor => {
                let Some(Hint::Given { gives, .. }) = Self::gives_of(given).filter(|_| code != 0) else { return None };
                let given = matches!(gives, Gives::Own { slot } if usize::from(slot) < receiver.len().min(LEAF) && Self::always_data(receiver, slot.into()));
                What::Given { reach: reach(Want::Given(code, gives))?, gives, given }
            }
        };
        if matches!(what, What::Given { .. }) {
            // SAFETY: the cache keeps it.
            kept.codes.push(unsafe { Code::from_id(code) });
        }
        kept.shapes.extend(used);
        Some(Case { own, plain: receiver.is_of_plain(), what })
    }

    fn reset(&self) {
        if let Some(met) = self.met() {
            self.remember(met);
        }
        let before = match self.far.get().map_or(0, |far| far.accessor.get()) {
            0 => self.shape.get(),
            accessor => accessor,
        };
        if before != 0 {
            self.far().last.set(before);
        }
        self.set_shape(0);
        self.string_kind.set(0);
        self.adds.set(false);
        self.depth.set(0);
        if let Some(far) = self.far.get() {
            far.accessor.set(0);
            far.given.set(0);
            far.code.set(0);
            far.called.set(0);
            far.to.set(0);
            far.absent.set(0);
            far.chain.iter().for_each(|c| c.set(0));
        }
    }

    #[inline]
    pub fn note_length(&self) {
        if self.string_kind.get() == STRING_LENGTH {
            return;
        }
        self.reset();
        self.string_kind.set(STRING_LENGTH);
    }

    pub fn fill_primitive<'scope>(&self, mc: &Mutation<'scope>, proto: JsObject<'scope>, name: &str) {
        self.fill_get(mc, proto, name);
        if self.shape.get() != 0 {
            self.string_kind.set(STRING_PROTO);
        }
    }

    pub fn string_value<'scope>(&self, proto: JsObject<'scope>) -> Option<Value<'scope>> {
        (self.string_kind.get() == STRING_PROTO).then(|| self.probe(proto)).flatten()
    }

    /// The export of the module that `o` stands for, if the last load found one at the same place.
    #[inline]
    pub fn export<'scope>(&self, o: JsObject<'scope>, name: &str) -> Option<Value<'scope>> {
        (self.string_kind.get() == EXPORT).then(|| Scope::namespace_value(o, self.slot.get() as usize, name)).flatten()
    }

    /// Which export the last load found, if the object stood for a module.
    #[inline]
    pub fn exported(&self) -> Option<usize> {
        (self.string_kind.get() == EXPORT).then_some(self.slot.get() as usize)
    }

    /// The export `name` of the module that `o` stands for, if the last load found one, with its place kept for machine code: the object,
    /// as a value, the number of the collections there were, and the address of the variable.
    pub fn keep_export<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str) -> Option<Value<'scope>> {
        let ResolvedBinding::Slot(env, slot) = Scope::namespace_slot(o, self.exported()?, name)? else { return None };
        let place = env.get().place(usize::from(slot));
        let kept = [Value::from(o).bits(), mc.generation(), place.addr() as u64];
        self.far().chain.iter().zip(kept).for_each(|(to, word)| to.set(word as usize));
        Some(env.load(usize::from(slot))).filter(|v| !matches!(v.kind(), ValueKind::Uninit))
    }

    #[inline(never)]
    fn probe<'scope>(&self, o: JsObject<'scope>) -> Option<Value<'scope>> {
        self.get(o)
    }

    fn holder<'scope>(&self, mut proto: Option<JsObject<'scope>>, depth: usize) -> Option<JsObject<'scope>> {
        let mut last = None;
        for c in self.chain(depth) {
            let p = proto?;
            let d = p.get();
            if addr(d) != c.get() || !plain(d) {
                return None;
            }
            proto = d.proto();
            last = Some(p);
        }
        last
    }

    fn chain_intact(&self, mut proto: Option<JsObject<'_>>, depth: usize) -> bool {
        for c in self.chain(depth) {
            let Some(p) = proto else { return false };
            let d = p.get();
            if addr(d) != c.get() || !plain(d) {
                return false;
            }
            proto = d.proto();
        }
        proto.is_none()
    }

    #[expect(clippy::inline_always, reason = "the property-load handler keeps its cache hit inline; with the string caller added the compiler stopped inlining it")]
    #[inline(always)]
    pub fn get<'scope>(&self, o: JsObject<'scope>) -> Option<Value<'scope>> {
        let want = self.shape.get();
        let d = o.get();
        if addr(d) != want || !readable(o) {
            return None;
        }
        let slot = self.slot.get() as usize;
        let holder = match self.depth.get() {
            0 => return d.props().read_data(slot),
            n => self.holder(d.proto(), usize::from(n))?,
        };
        holder.props().read_data(slot)
    }

    /// The accessor that a load or store found the last time, if `o` still leads to one there.
    #[inline]
    pub fn accessor<'scope>(&self, o: JsObject<'scope>) -> Option<Accessor<'scope>> {
        let want = self.far.get()?.accessor.get();
        let d = o.get();
        if want == 0 || addr(d) != want || !readable(o) {
            return None;
        }
        let slot = self.slot.get() as usize;
        let slot = match self.depth.get() {
            0 => d.props().slot(slot),
            n => self.holder(d.proto(), usize::from(n))?.get().props().slot(slot),
        };
        match slot {
            Slot::Accessor { get, set } => Self::leads(o, get).then_some(Accessor { get, set }),
            Slot::Data(_) => None,
        }
    }

    /// Whether what was found for objects of the shape of `o` holds for `o` too, if it is the getter `get`. That of the `length` of typed arrays is only
    /// kept for those: arrays and strings may have the same shape and prototype, but a `length` of their own.
    #[inline]
    fn leads(o: JsObject<'_>, get: Option<JsObject<'_>>) -> bool {
        !o.is_plain() || !get.is_some_and(Self::says_length)
    }

    fn says_length(get: JsObject<'_>) -> bool {
        get.native().is_some_and(|native| native.reads == Reads::TypedArrayLength)
    }

    /// What the getter that a load found the last time gives for `o`, if it only reads a number.
    #[inline]
    pub fn number(&self, o: JsObject<'_>) -> Option<f64> {
        let native = self.accessor(o)?.get?.native()?;
        native.reads.of(o)
    }

    /// The getter that was just found needs no call, so that machine code asks for what it gives first, or does it itself if that is `known`.
    pub fn note_given(&self, known: Option<(Code, Gives)>) {
        let Some(far) = self.far.get() else { return };
        far.reads.set(Reads::Given);
        if let Some((code, gives)) = known.filter(|_| far.accessor.get() > DICT)
            && let Ok(slot) = u16::try_from(self.slot.get())
        {
            far.code.set(code.id());
            far.given.set(Self::given(self.depth.get(), slot, gives));
        }
    }

    /// The getter that was just found is that function, and is called.
    pub fn note_called(&self, func: FuncId) {
        if let Some(far) = self.far.get() {
            far.called.set(func.0 as usize + 1);
        }
    }

    /// The getter that was called the last time, if one was found.
    pub fn called(&self) -> Option<FuncId> {
        let far = self.far.get().filter(|far| far.accessor.get() > DICT)?;
        Some(FuncId(far.called.get().checked_sub(1)?.try_into().ok()?))
    }

    /// Whether the cache is about objects of the shape of `o`.
    pub fn is_for(&self, o: JsObject<'_>) -> bool {
        self.shape.get() == addr(o.get())
    }

    /// Whether the getter that a load found the last time is that for the length of typed arrays, and `o` leads there.
    #[inline]
    pub fn reads_length(&self, o: JsObject<'_>) -> bool {
        self.accessor(o).and_then(|found| found.get?.native().map(|native| native.reads)) == Some(Reads::TypedArrayLength)
    }

    /// Whether `length` of the typed array `o`, of any kind, is the getter for that, two prototypes above it as with all that no script changed.
    pub fn has_plain_length(o: JsObject<'_>) -> bool {
        let d = o.get();
        if !matches!(o.borrow().kind, ObjectKind::TypedArray(..)) || addr(d) != EMPTY {
            return false;
        }
        let Some(first) = d.proto().filter(|p| plain(p.get()) && p.get().position("length").is_none()) else { return false };
        let Some(second) = first.get().proto().filter(|p| plain(p.get())) else { return false };
        let Some(at) = second.get().position("length") else { return false };
        matches!(second.get().props().slot(at), Slot::Accessor { get: Some(get), .. } if Self::says_length(get))
    }

    /// Whether `o` still has no property with the name, as the last time.
    #[inline]
    pub fn absent(&self, o: JsObject<'_>) -> bool {
        let Some(far) = self.far.get() else { return false };
        let d = o.get();
        far.absent.get() != 0 && addr(d) == far.absent.get() && plain(d) && self.chain_intact(d.proto(), usize::from(self.depth.get()))
    }

    /// What the cache was just filled with by a load of `name`, unless that is something special.
    pub fn lookup(&self, name: u64) -> Option<Lookup> {
        if self.adds.get() || self.string_kind.get() != 0 {
            return None;
        }
        let (missing, accessor) = self.far.get().map_or((0, 0), |far| (far.absent.get(), far.accessor.get()));
        let (shape, kind) = match (missing, accessor) {
            (0, 0) => (self.shape.get(), Kind::Data),
            (0, shape) => (shape, Kind::Accessor),
            (shape, _) => (shape, Kind::Absent),
        };
        let depth = usize::from(self.depth.get());
        let mut lookup = Lookup { shape, name, slot: self.slot.get(), depth: self.depth.get(), kind, ..Lookup::default() };
        lookup.chain.get_mut(..depth)?.iter_mut().zip(self.chain(depth)).for_each(|(to, c)| *to = c.get());
        (shape != 0 && shape != DICT).then_some(lookup)
    }

    /// What the cache was just filled with by an assignment to a property of `o`, unless that is something special.
    pub fn stored(&self, o: JsObject<'_>, name: u64) -> Option<Stored> {
        let shape = self.shape.get();
        if shape == 0 || shape == DICT || self.string_kind.get() != 0 || !o.is_plain() {
            return None;
        }
        let mut stored = Stored { shape, name, slot: self.slot.get(), ..Stored::default() };
        if self.adds.get() {
            let depth = usize::from(self.depth.get());
            stored.to = self.far.get()?.to.get();
            stored.chain.get_mut(..depth)?.iter_mut().zip(self.chain(depth)).for_each(|(to, c)| *to = c.get());
        } else {
            stored.chain[0] = o.get().proto().map_or(0, |p| addr(p.get()));
        }
        Some(stored)
    }

    /// Where in an object the last store wrote, if the property was there before.
    pub fn written(&self) -> Option<usize> {
        let own = self.shape.get() > DICT && !self.adds.get() && self.string_kind.get() == 0 && self.depth.get() == 0;
        own.then_some(self.slot.get() as usize)
    }

    /// Assigns `v` to the property that `stored` is about in `o`, which has its shape. False, and nothing is done, if that takes more.
    #[inline]
    pub fn store<'scope>(mc: &Mutation<'scope>, o: JsObject<'scope>, stored: &Stored, v: Value<'scope>) -> bool {
        let d = o.get();
        if !d.is_plain() {
            return false;
        }
        let Some(to) = key(stored.to) else { return d.props().write_data(mc, stored.slot as usize, v) };
        let mut proto = d.proto();
        for &shape in stored.chain.iter().take_while(|&&shape| shape != 0) {
            let Some(p) = proto.filter(|p| addr(p.get()) == shape && plain(p.get())) else { return false };
            proto = p.get().proto();
        }
        if proto.is_some() || d.non_extensible() {
            return false;
        }
        // SAFETY: the tables start anew with each collection, so the shape is there.
        let to = unsafe { to.handle() };
        let leads = d.leads_to(to);
        if leads {
            o.push_to(mc, to, Slot::Data(v));
        }
        leads
    }

    /// Whether it holds nothing yet.
    #[inline]
    pub fn is_new(&self) -> bool {
        self.shape.get() == 0 && self.string_kind.get() == 0 && self.far.get().is_none_or(|far| far.accessor.get() == 0 && far.absent.get() == 0)
    }

    /// Whether so many shapes came to the instruction that it does not matter which ones come yet.
    #[inline]
    pub fn met_many(&self) -> bool {
        self.far.get().is_some_and(|far| far.varied.get() && (far.accessors.get() == MANY || far.others.borrow().len() > CASES))
    }

    /// Another instruction with the same name did what this one was to do for an object of the shape `now`.
    #[inline]
    pub fn meets_known(&self, now: usize) {
        let mine = match self.shape.get() {
            0 => self.far.get().map_or(0, |far| far.accessor.get().max(far.absent.get())),
            shape => shape,
        };
        if mine != 0 && mine != now {
            self.far().varied.set(true);
        }
    }

    /// Fills the cache with what another instruction found, unless it holds something already: then the objects have many shapes.
    #[inline]
    pub fn adopt(&self, found: &Lookup) {
        self.meets_known(found.shape);
        if found.kind == Kind::Accessor {
            let far = self.far();
            far.accessors.set(MANY.min(far.accessors.get() + 1));
        }
        if self.met().is_some_and(|met| met.found.shape != found.shape) {
            self.remember(Met { found: *found, given: 0, code: 0 });
        }
        if found.kind != Kind::Data || self.shape.get() != 0 || self.string_kind.get() != 0 || self.far.get().is_some_and(|far| far.accessor.get() != 0 || far.absent.get() != 0) {
            return;
        }
        if found.depth > 0 {
            let far = self.far();
            far.chain.iter().zip(&found.chain[..usize::from(found.depth)]).for_each(|(to, &c)| to.set(c));
        }
        self.adds.set(false);
        self.slot.set(found.slot);
        self.depth.set(found.depth);
        self.set_shape(found.shape);
    }

    /// The object with the property that `found` is about in `o`, which has its shape, or the last of its prototypes if there is none.
    #[inline]
    pub(crate) fn holder_of<'scope>(o: JsObject<'scope>, found: &Lookup) -> Option<JsObject<'scope>> {
        let mut holder = o;
        for &shape in &found.chain[..usize::from(found.depth)] {
            holder = holder.get().proto()?;
            let d = holder.get();
            if addr(d) != shape || !plain(d) {
                return None;
            }
        }
        Some(holder)
    }

    /// The property that `found` is about in `o`, which has its shape.
    #[inline]
    pub fn follow<'scope>(o: JsObject<'scope>, found: &Lookup) -> Option<Found<'scope>> {
        let holder = Self::holder_of(o, found)?;
        match found.kind {
            Kind::Data => holder.get().props().read_data(found.slot as usize).map(Found::Value),
            Kind::Accessor => Lookups::getter(holder, found.slot).filter(|found| !matches!(found, Found::Getter(get) if !Self::leads(o, Some(*get)))),
            Kind::Absent => holder.get().proto().is_none().then_some(Found::Value(Value::Undefined)),
        }
    }

    fn data(s: Slot<'_>) -> Option<Value<'_>> {
        match s {
            Slot::Data(v) if v.as_lazy().is_none() => Some(v),
            _ => None,
        }
    }

    pub fn fill_get<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str) {
        self.fill_any(mc, o, name);
        // Others of the shape have it for themselves, see [`Self::leads`].
        if name == "length" && !o.is_plain() && !self.accessor(o).and_then(|found| found.get).is_some_and(Self::says_length) {
            self.reset();
        }
    }

    fn fill_any<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str) {
        self.reset();
        let d = o.get();
        let typed = !d.is_plain() && readable(o);
        // Only of other objects it is special, as are names that start like a number.
        let ordinary = d.is_plain() && d.has_ordinary_properties() && name != "length";
        if !ordinary && !Self::name_ok(name) && !(typed && name == "length") && !Self::has_own(d, name) {
            return;
        }
        if !d.is_plain() && !typed {
            if let Some(i) = Scope::namespace_index(o, name).and_then(|i| u32::try_from(i).ok()) {
                self.slot.set(i);
                self.string_kind.set(EXPORT);
            }
            return;
        }
        if d.props().is_dict() {
            return;
        }
        let recv = addr(d);
        if let Some(i) = d.props().position(name) {
            return self.found(d, i, recv, 0);
        }
        let mut proto = d.proto();
        let mut depth = 0;
        for (level, c) in self.far().chain.iter().enumerate() {
            let Some(p) = proto else { break };
            let d = p.get();
            // Classes with many methods
            if d.props().is_dict() {
                d.settle(mc);
            }
            if !plain(d) {
                return;
            }
            c.set(addr(d));
            if let Some(i) = d.props().position(name) {
                return self.found(d, i, recv, level + 1);
            }
            proto = d.proto();
            depth = level + 1;
        }
        if proto.is_none() {
            self.depth.set(u8::try_from(depth).unwrap_or(u8::MAX));
            self.far().absent.set(recv);
            self.meets(recv);
        }
    }

    /// Property `i` of `holder` is what an object of shape `shape` has at `depth`.
    fn found(&self, holder: &Object<'_>, i: usize, shape: usize, depth: usize) {
        self.set_slot(shape, i, depth);
        if let Slot::Accessor { get, .. } = holder.props().slot(i) {
            let far = self.far();
            far.accessor.set(shape);
            far.accessors.set(MANY.min(far.accessors.get() + 1));
            let reads = |get: JsObject<'_>| match get.native() {
                Some(native) => native.reads,
                None if get.native_closure().is_some_and(|(_, constant)| constant) => Reads::Constant,
                None => Reads::Nothing,
            };
            self.far().reads.set(get.map_or(Reads::Nothing, reads));
            self.set_shape(0);
        }
    }

    fn set_slot(&self, shape: usize, slot: usize, depth: usize) {
        self.meets(shape);
        if let (Ok(slot), Ok(depth)) = (u32::try_from(slot), u8::try_from(depth)) {
            self.slot.set(slot);
            self.depth.set(depth);
            self.set_shape(shape);
        }
    }

    #[inline]
    pub fn set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, v: Value<'scope>, assign: bool) -> bool {
        let want = self.shape.get();
        let d = o.get();
        if addr(d) != want || !d.is_plain() {
            return false;
        }
        if !self.adds.get() {
            return d.props().write_data(mc, self.slot.get() as usize, v);
        }
        if d.props().is_dict() || d.non_extensible() || (assign && !self.chain_intact(d.proto(), usize::from(self.depth.get()))) {
            return false;
        }
        let Some(to) = self.far.get().and_then(|far| key(far.to.get())) else { return false };
        // SAFETY: the cache keeps the shape.
        let to = unsafe { to.handle() };
        let leads = d.leads_to(to);
        if leads {
            o.push_to(mc, to, Slot::Data(v));
        }
        leads
    }

    pub fn fill_set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str, before: Before, assign: bool) {
        self.reset();
        let d = o.get();
        if !(Self::name_ok(name) || Self::has_own(d, name) && addr(d) == before.shape) || !before.plain {
            return;
        }
        let own = d.props().position(name).filter(|&i| matches!(d.props().slot(i), Slot::Data(_)));
        let Some(i) = own else {
            // A setter, or nothing that can be kept: a load would find the same.
            if assign && addr(d) == before.shape {
                self.fill_get(mc, o, name);
                self.set_shape(0);
                if let Some(far) = self.far.get() {
                    far.sets.set(true);
                }
            }
            return;
        };
        if !plain(d) {
            return;
        }
        let now = addr(d);
        if now == before.shape {
            if d.props().attrs(i).writable() {
                self.set_slot(now, i, 0);
            }
            return;
        }
        if d.props().len() != before.len + 1 || i != before.len {
            return;
        }
        let far = self.far();
        if assign {
            let mut proto = d.proto();
            let mut depth = 0;
            while let Some(p) = proto {
                let Some(c) = far.chain.get(depth) else { return };
                let pd = p.get();
                if !plain(pd) || pd.props().position(name).is_some() {
                    return;
                }
                c.set(addr(pd));
                proto = pd.proto();
                depth += 1;
            }
            self.depth.set(u8::try_from(depth).unwrap_or(u8::MAX));
        }
        far.to.set(now);
        far.root.set(d.props().shape().map_or(0, |shape| shape.get().get().root()));
        self.slot.set(u32::try_from(i).unwrap_or(u32::MAX));
        self.adds.set(true);
        self.meets(before.shape);
        self.set_shape(before.shape);
    }
}

pub struct GlobalIc {
    scope: Cell<usize>,
    global: Cell<usize>,
    slot: Cell<u32>,
    writable: Cell<bool>,
    /// An accessor was found.
    accessor: Cell<bool>,
    /// It is a variable declared by `let`, `const` or `class` in a script, which no object has.
    lexical: Cell<bool>,
    /// See [`Mutation::generation`]: only then is the value at the address `place`, for as long as both objects keep their shapes.
    generation: Cell<u64>,
    place: Cell<usize>,
}

impl Default for GlobalIc {
    fn default() -> Self {
        Self { scope: Cell::new(0), global: Cell::new(0), slot: Cell::new(0), writable: Cell::new(false), accessor: Cell::new(false), lexical: Cell::new(false), generation: Cell::new(u64::MAX), place: Cell::new(0) }
    }
}

/// The layout, for machine code.
impl GlobalIc {
    pub const SIZE: usize = size_of::<Self>();
    pub const SCOPE: usize = core::mem::offset_of!(Self, scope);
    pub const GLOBAL: usize = core::mem::offset_of!(Self, global);
    pub const GENERATION: usize = core::mem::offset_of!(Self, generation);
    pub const PLACE: usize = core::mem::offset_of!(Self, place);
    pub const WRITABLE: usize = core::mem::offset_of!(Self, writable);
}

impl GlobalIc {
    #[inline]
    pub fn locate<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<(JsObject<'scope>, usize)> {
        let want = self.scope.get();
        if want == 0 || self.lexical.get() || addr(scope.get()) != want {
            return None;
        }
        let holder = match self.global.get() {
            0 => scope,
            g if addr(global.get()) == g => global,
            _ => return None,
        };
        Some((holder, self.slot.get() as usize))
    }

    #[inline]
    pub fn get<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<Value<'scope>> {
        let (o, at) = self.locate(scope, global)?;
        Ic::data(o.get().props().slot(at))
    }

    /// The variable that [`Self::note_lexical`] was for, if nothing was declared or collected since.
    #[inline]
    pub fn lexical<'scope>(&self, mc: &Mutation<'scope>, scope: JsObject<'scope>) -> Option<Value<'scope>> {
        if !self.lexical.get() || self.generation.get() != mc.generation() || addr(scope.get()) != self.scope.get() {
            return None;
        }
        // SAFETY: the context of a script is there for as long as the realm, and nothing moved it.
        let v = unsafe { (*core::ptr::with_exposed_provenance::<ValueCell<'scope>>(self.place.get())).get() };
        (!matches!(v.kind(), ValueKind::Uninit)).then_some(v)
    }

    /// The variable was found at `place` in the context of a script. Names that are declared later are in `scope` then.
    pub fn note_lexical<'scope>(&self, mc: &Mutation<'scope>, scope: JsObject<'scope>, place: *const (), writable: bool) {
        self.lexical.set(true);
        self.accessor.set(false);
        self.global.set(0);
        self.writable.set(writable);
        self.scope.set(addr(scope.get()));
        self.place.set(place.expose_provenance());
        self.generation.set(if scope.get().props().is_dict() { u64::MAX } else { mc.generation() });
    }

    /// The variable's value, if it is where it was the last time. Notes where that is for machine code.
    pub fn find<'scope>(&self, mc: &Mutation<'scope>, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<Value<'scope>> {
        let Some((o, at)) = self.locate(scope, global) else { return self.lexical(mc, scope) };
        let v = Ic::data(o.get().props().slot(at))?;
        // A dictionary has no shape that would be another when a value moves.
        self.note_place(mc, o, at);
        Some(v)
    }

    /// Slot `at` of `o`, one of the two objects, is where the variable is.
    pub fn note_place<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, at: usize) {
        if let Some(place) = o.get().props().place(at) {
            self.place.set(place.expose_provenance());
            self.generation.set(mc.generation());
        }
    }

    /// Whether the variable was found the last time, and is no accessor.
    pub fn is_data(&self) -> bool {
        self.scope.get() != 0 && !self.accessor.get()
    }

    /// The getter that the last load found, if it is still there.
    #[inline]
    pub fn getter<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<JsObject<'scope>> {
        if !self.accessor.get() {
            return None;
        }
        let (o, at) = self.locate(scope, global)?;
        match o.get().props().slot(at) {
            Slot::Accessor { get, .. } => get,
            Slot::Data(_) => None,
        }
    }

    #[inline]
    pub fn writable<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<(JsObject<'scope>, usize)> {
        self.locate(scope, global).filter(|_| self.writable.get())
    }

    pub fn fill<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>, name: &str) {
        self.scope.set(0);
        self.global.set(0);
        self.place.set(0);
        self.lexical.set(false);
        self.generation.set(u64::MAX);
        let is_accessor = |d: &Object<'_>, i| matches!(d.props().slot(i), Slot::Accessor { .. });
        let own = |d: &Object<'_>| d.position(name);
        let (sd, gd) = (scope.get(), global.get());
        if sd.props().is_dict() {
            return;
        }
        let (holder, at) = match own(sd) {
            Some(at) => (None, at),
            None if gd.props().is_dict() => return,
            None => match own(gd) {
                Some(at) => (Some(gd), at),
                None => return,
            },
        };
        let Ok(slot) = u32::try_from(at) else { return };
        self.global.set(holder.map_or(0, addr));
        self.slot.set(slot);
        self.accessor.set(is_accessor(holder.unwrap_or(sd), at));
        self.writable.set(holder.unwrap_or(sd).props().attrs(at).writable());
        self.scope.set(addr(sd));
    }
}

#[derive(Clone)]
pub struct PropertyFeedback {
    pub shape: Option<ShapeKey>,
    pub slot: usize,
    pub depth: usize,
    pub chain: Vec<ShapeKey>,
    pub to: Option<ShapeKey>,
}

impl Ic {
    pub fn feedback(&self) -> Option<PropertyFeedback> {
        if self.string_kind.get() != 0 {
            return None;
        }
        self.recorded()
    }

    pub fn string_feedback(&self) -> Option<StringFeedback> {
        match self.string_kind.get() {
            STRING_LENGTH => Some(StringFeedback::Length),
            STRING_PROTO => self.recorded().map(StringFeedback::Proto),
            _ => None,
        }
    }

    fn recorded(&self) -> Option<PropertyFeedback> {
        let shape = match self.shape.get() {
            0 => return None,
            EMPTY => None,
            a => Some(key(a)?),
        };
        let depth = usize::from(self.depth.get());
        let adds = self.adds.get();
        let levels = depth.min(DEPTH);
        let chain = self.chain(levels).iter().map(|c| key(c.get())).collect::<Option<Vec<_>>>()?;
        let to = if adds { Some(key(self.far.get()?.to.get())?) } else { None };
        let slot = to.map_or(self.slot.get() as usize, |t| unsafe { t.shape() }.len() - 1);
        Some(PropertyFeedback { shape, slot, depth, chain, to })
    }
}

#[derive(Clone)]
pub enum StringFeedback {
    Length,
    Proto(PropertyFeedback),
}

#[derive(Clone)]
pub struct GlobalFeedback {
    pub scope: Option<ShapeKey>,
    pub global: Option<ShapeKey>,
    pub slot: usize,
    pub writable: bool,
}

impl GlobalIc {
    pub fn feedback(&self) -> Option<GlobalFeedback> {
        if self.accessor.get() {
            return None;
        }
        let scope = match self.scope.get() {
            0 | DICT => return None,
            EMPTY => None,
            a => Some(key(a)?),
        };
        let global = match self.global.get() {
            0 => None,
            EMPTY | DICT => return None,
            g => Some(key(g)?),
        };
        Some(GlobalFeedback { scope, global, slot: self.slot.get() as usize, writable: self.writable.get() })
    }
}

impl Ic {
    pub fn trace_keys(&self, t: &mut Tracer<'_>) {
        let far = self.far.get().filter(|_| self.exported().is_none()).into_iter().flat_map(|far| far.chain.iter().chain([&far.accessor, &far.to, &far.absent]));
        far.chain([&self.shape]).filter_map(|addr| key(addr.get())).for_each(|k| k.trace(t));
        if let Some(far) = self.far.get() {
            let others = far.others.borrow();
            others.iter().flat_map(|met| met.found.chain.into_iter().chain([met.found.shape])).filter_map(key).for_each(|k| k.trace(t));
            for code in others.iter().map(|met| met.code).chain([far.code.get()]).filter(|&code| code != 0) {
                // SAFETY: it is the number of one, which is kept by this from when it was noted.
                unsafe { Code::from_id(code) }.trace(t);
            }
        }
    }
}

impl GlobalIc {
    pub fn trace_keys(&self, t: &mut Tracer<'_>) {
        [&self.scope, &self.global].into_iter().filter_map(|addr| key(addr.get())).for_each(|k| k.trace(t));
    }
}

/// The types an arithmetic or compare instruction has seen (Discussion #153, 6a): its operands and, for an
/// arithmetic one, its result.
#[derive(Default)]
pub struct TypeHistory(Cell<u8>);

impl TypeHistory {
    /// A number that is an int32 (not `-0`).
    pub const INT32: u8 = 1;
    /// Any other number.
    pub const F64: u8 = 2;
    pub const STRING: u8 = 4;
    pub const BIGINT: u8 = 8;
    /// Anything else: undefined, null, booleans, symbols, objects.
    pub const OTHER: u8 = 16;
    /// An int32 operation whose result was not an int32.
    pub const OVERFLOW: u8 = 32;

    pub fn of(v: Value<'_>) -> u8 {
        match v.kind() {
            ValueKind::Number(n) => {
                #[expect(clippy::cast_possible_truncation, reason = "checked to round-trip")]
                let int = n == f64::from(n as i32) && !(n == 0.0 && n.is_sign_negative());
                if int { Self::INT32 } else { Self::F64 }
            }
            ValueKind::String(_) => Self::STRING,
            ValueKind::BigInt(_) => Self::BIGINT,
            _ => Self::OTHER,
        }
    }

    #[inline]
    pub fn record(&self, seen: u8) {
        let old = self.0.get();
        if old | seen != old {
            self.0.set(old | seen);
        }
    }

    pub fn seen(&self) -> u8 {
        self.0.get()
    }
}

/// What a call has seen (6d): nothing yet, one target, or several.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallSeen {
    #[default]
    None,
    /// A closure of this function.
    Function(FuncId),
    /// Bound functions of closures of this one, without arguments of their own.
    Bound(FuncId),
    /// A native function, by address.
    Native(usize),
    Many,
}

/// The call feedback of one instruction, and how often it ran.
#[derive(Default)]
pub struct CallIc(Cell<CallSeen>, Cell<u32>, core::cell::OnceCell<Box<Cell<[CallSeen; FEW]>>>, Cell<j8framework::Asks>);

/// So many functions of one call are noted, in the order in which it met them. After more it says nothing about what comes next, and there is
/// [`CallSeen::Many`] among them.
const FEW: usize = 4;

impl CallIc {
    #[inline]
    pub fn record(&self, callee: Value<'_>) {
        self.1.set(self.1.get().saturating_add(1));
        let now = match callee.kind() {
            ValueKind::Object(o) => match (o.closure(), o.native()) {
                (Some(c), _) => CallSeen::Function(c.func),
                (None, Some(n)) => CallSeen::Native(n.f as usize),
                _ => o.get().bound_to().and_then(|(target, _)| target.as_object()?.closure()).map_or(CallSeen::Many, |c| CallSeen::Bound(c.func)),
            },
            _ => CallSeen::Many,
        };
        let old = self.0.get();
        if old == now {
            return;
        }
        if old == CallSeen::None {
            self.3.set(callee.as_object().and_then(|o| o.native()).map_or_else(Default::default, |native| native.asks));
            return self.0.set(now);
        }
        self.0.set(CallSeen::Many);
        let all = self.2.get_or_init(|| Box::new(Cell::new([old, CallSeen::None, CallSeen::None, CallSeen::None])));
        let mut few = all.get();
        if few.contains(&now) || few.contains(&CallSeen::Many) {
            return;
        }
        match few.iter_mut().find(|seen| **seen == CallSeen::None) {
            Some(free) => *free = now,
            None => few[0] = CallSeen::Many,
        }
        all.set(few);
    }

    /// The functions that it was if there were several, but few, or that one: each with whether it was called through bound ones.
    pub fn targets(&self) -> impl Iterator<Item = (FuncId, bool)> {
        let few = match self.2.get().map(|all| all.get()) {
            _ if self.0.get() != CallSeen::Many => [self.0.get(), CallSeen::None, CallSeen::None, CallSeen::None],
            Some(few) if !few.contains(&CallSeen::Many) => few,
            _ => [CallSeen::None; FEW],
        };
        few.into_iter().filter_map(|seen| match seen {
            CallSeen::Function(func) => Some((func, false)),
            CallSeen::Bound(func) => Some((func, true)),
            _ => None,
        })
    }

    pub fn seen(&self) -> CallSeen {
        self.0.get()
    }

    /// What it only looks up, if it has been one method of a map or set that does that.
    pub fn asks(&self) -> Option<j8framework::Asks> {
        matches!(self.0.get(), CallSeen::Native(_)).then(|| self.3.get()).filter(|&asks| asks != j8framework::Asks::Nothing)
    }

    pub fn count(&self) -> u32 {
        self.1.get()
    }
}
