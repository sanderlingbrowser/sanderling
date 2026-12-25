use alloc::vec::Vec;
use core::fmt;
use core::ptr::NonNull;
use paragc::{Ephemerons, WeakEdge};

use crate::{JsObject, Mutation, Object, ScopeLocal, SymbolData, Trace, Tracer, Value, ValueBits, ValueKind, ValueTag, Weak};

paragc::brand!(pub ObjectBrand = for<'heap, 'scope> Object<'scope>);
paragc::brand!(pub SymbolBrand = for<'heap, 'scope> SymbolData);

pub enum WeakTarget<'scope> {
    Object(Weak<'scope, ObjectBrand>),
    Symbol(Weak<'scope, SymbolBrand>),
}

unsafe impl Trace for WeakTarget<'_> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut Tracer<'_>) {}
}

impl fmt::Debug for WeakTarget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_cleared() { "WeakTarget(cleared)" } else { "WeakTarget" })
    }
}

impl<'scope> WeakTarget<'scope> {
    pub fn new(mc: &Mutation<'scope>, v: Value<'scope>) -> Option<Self> {
        match v.kind() {
            ValueKind::Object(o) => Some(Self::Object(mc.weak::<ObjectBrand>(o))),
            ValueKind::Symbol(s) => Some(Self::Symbol(mc.weak::<SymbolBrand>(s))),
            _ => None,
        }
    }

    pub fn get(&self, mc: &Mutation<'scope>) -> Option<Value<'scope>> {
        match self {
            Self::Object(w) => mc.upgrade(w).map(Value::from),
            Self::Symbol(w) => mc.upgrade(w).map(Value::from),
        }
    }

    pub fn is_cleared(&self) -> bool {
        match self {
            Self::Object(w) => w.is_cleared(),
            Self::Symbol(w) => w.is_cleared(),
        }
    }
}

/// The bits of a key that can be in a table: they say its address, and whether it is an object or a symbol.
#[inline]
fn address(v: Value<'_>) -> Option<u64> {
    const OBJECT: u64 = ValueBits::boxed(ValueTag::OBJECT, 0) >> ValueBits::TAG_SHIFT;
    const SYMBOL: u64 = ValueBits::boxed(ValueTag::SYMBOL, 0) >> ValueBits::TAG_SHIFT;
    let tag = v.bits() >> ValueBits::TAG_SHIFT;
    (tag == OBJECT || tag == SYMBOL).then_some(v.bits())
}

/// What a value refers to, for a weak table: a string or number refers to nothing here, as only the references that need watching count.
struct Referent<'a, 'scope>(&'a mut Value<'scope>);

// SAFETY: a value refers to a live object of its heap, and the address given back is that of the same object, moved.
unsafe impl WeakEdge for Referent<'_, '_> {
    fn data(&self) -> Option<NonNull<u8>> {
        match self.0.kind() {
            ValueKind::Object(o) => o.data(),
            ValueKind::Symbol(s) => s.data(),
            _ => None,
        }
    }

    fn set_data(&mut self, data: NonNull<u8>) {
        *self.0 = match self.0.kind() {
            ValueKind::Object(mut o) => {
                o.set_data(data);
                o.into()
            }
            ValueKind::Symbol(mut s) => {
                s.set_data(data);
                s.into()
            }
            v => v.into(),
        };
    }
}

unsafe impl Trace for Referent<'_, '_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.0.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.0.relocate(t);
    }
}

/// A place of a table. One that was never used has `undefined` for a key, and one whose key is gone has `null`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct Entry<'scope> {
    /// An object or a symbol.
    key: Value<'scope>,
    value: Value<'scope>,
}

/// The entries of a table without any, for who only looks at [`WeakTable::front`]: there is always an empty one.
static NO_ENTRIES: [u64; 2] = [ValueBits::UNDEFINED; 2];

impl Entry<'_> {
    const EMPTY: Self = Self { key: Value::Undefined, value: Value::Undefined };
    const GONE: Self = Self { key: Value::Null, value: Value::Undefined };
}

/// A map that does not keep its keys alive, nor a value whose key is only reachable through the value.
///
/// Key and value are next to each other, at the place that the key's address says or the next free one after it: programs that keep what they
/// know about objects in such maps ask for it all the time, and each piece of memory to look at is one to wait for.
///
/// Programs also have many such maps with a single key each, one behind the other. So what was found last is in the table itself.
#[derive(Debug)]
pub struct WeakTable<'scope> {
    /// The bits of the key and value found last, or zeros, which are no key: only good until a collection or change.
    last: crate::IsoCell<[u64; 2]>,
    /// Where the entries are, and what to keep of a number to have it be one of theirs, for machine code: these go with `entries`.
    front: usize,
    mask: usize,
    /// None, or a power of two of them.
    entries: Vec<Entry<'scope>>,
    /// The collector moved keys: they are not at their places.
    moved: bool,
    /// How many places are not empty.
    used: usize,
    /// How many of these have no key any more.
    holes: usize,
}

unsafe impl Trace for WeakTable<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        let table = NonNull::from(self);
        for (i, e) in self.entries.iter().enumerate() {
            let Entry { mut key, mut value } = *e;
            if address(key).is_some() && t.weak_key(table, Self::number(i), &Referent(&mut key)) {
                t.weak_value(&Referent(&mut value));
            }
        }
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        for i in 0..self.entries.len() {
            self.relocate_entry(i, t);
        }
    }
}

// SAFETY: both methods touch only the entry given, and what is not good any more then. The table is in a boxed collection, and changes only while scripts run.
unsafe impl Ephemerons for WeakTable<'_> {
    fn live(&mut self, entry: u32, t: &mut Tracer<'_>) {
        self.relocate_entry(entry as usize, t);
    }

    fn dead(&mut self, entry: u32) {
        self.empty(entry as usize);
    }
}

impl Default for WeakTable<'_> {
    fn default() -> Self {
        Self { last: crate::IsoCell::default(), front: (&raw const NO_ENTRIES).expose_provenance(), mask: 0, entries: Vec::new(), moved: false, used: 0, holes: 0 }
    }
}

/// How machine code finds what a key that is in a table has: its bits times [`Self::FACTOR`], of which [`Self::SHIFT`] go, say at which entry
/// to begin. Only an entry with the very bits says anything: one that is not where it is looked for may still be there.
impl WeakTable<'_> {
    pub(crate) const LAST: usize = core::mem::offset_of!(Self, last);
    pub(crate) const FRONT: usize = core::mem::offset_of!(Self, front);
    pub(crate) const MASK: usize = core::mem::offset_of!(Self, mask);
    pub(crate) const FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
    pub(crate) const SHIFT: u32 = 32;
    pub(crate) const ENTRY: usize = size_of::<Entry<'static>>();
    pub(crate) const VALUE: usize = core::mem::offset_of!(Entry<'static>, value);
}

const _: () = assert!(core::mem::offset_of!(Entry<'static>, key) == 0 && WeakTable::ENTRY == size_of_val(&NO_ENTRIES));

impl<'scope> WeakTable<'scope> {
    const LEAST: usize = 4;

    fn number(i: usize) -> u32 {
        u32::try_from(i).expect("fewer than 2^32 entries")
    }

    fn empty(&mut self, i: usize) {
        self.last.set([0; 2]);
        if address(self.entries[i].key).is_some() {
            self.entries[i] = Entry::GONE;
            self.holes += 1;
        }
    }

    fn relocate_entry(&mut self, i: usize, t: &mut Tracer<'_>) {
        self.last.set([0; 2]);
        let table = NonNull::from(&mut *self);
        let e = &mut self.entries[i];
        let Some(at) = address(e.key) else { return };
        if t.weak_key_relocate(table, Self::number(i), &mut Referent(&mut e.key)) {
            t.weak_value_relocate(&mut Referent(&mut e.value));
            self.moved |= address(e.key) != Some(at);
        }
    }

    /// Where to look for the key with the bits `at` first. There must be entries.
    #[inline]
    fn place(&self, at: u64) -> usize {
        (at.wrapping_mul(Self::FACTOR) >> Self::SHIFT) as usize & (self.entries.len() - 1)
    }

    /// The entry with the key with the bits `at`, or else the empty one where the search ended, if there are entries.
    #[inline]
    fn find(&self, at: u64) -> Result<usize, Option<usize>> {
        if self.entries.is_empty() {
            return Err(None);
        }
        let mut i = self.place(at);
        loop {
            // There is always an empty one.
            let key = self.entries[i].key;
            if key.bits() == at {
                return Ok(i);
            }
            if key.bits() == ValueBits::UNDEFINED {
                return Err(Some(i));
            }
            i = (i + 1) & (self.entries.len() - 1);
        }
    }

    /// Puts all entries at their places, with room for one more.
    #[cold]
    fn renew(&mut self) {
        self.last.set([0; 2]);
        let live = self.used - self.holes;
        let mut size = Self::LEAST;
        while size * 5 < (live + 1) * 8 {
            size *= 2;
        }
        let old = core::mem::replace(&mut self.entries, alloc::vec![Entry::EMPTY; size]);
        (self.front, self.mask) = (self.entries.as_ptr().expose_provenance(), size - 1);
        (self.moved, self.used, self.holes) = (false, live, 0);
        for e in old {
            let Some(at) = address(e.key) else { continue };
            let mut i = self.place(at);
            while !matches!(self.entries[i].key.kind(), ValueKind::Undefined) {
                i = (i + 1) & (size - 1);
            }
            self.entries[i] = e;
        }
    }

    #[inline]
    fn fresh(&mut self) {
        if self.moved {
            self.renew();
        }
    }

    /// Leaves freeing what the table holds to a collection, which also removes the entry.
    fn hold(mc: &Mutation<'scope>, v: Value<'scope>) {
        match v.kind() {
            ValueKind::Object(o) => mc.gc_scope().stick(o),
            ValueKind::Symbol(s) => mc.gc_scope().stick(s),
            _ => {}
        }
    }

    /// [`Self::get`], if that needs no change of the table.
    #[inline]
    pub fn peek(&self, key: Value<'scope>) -> Option<Option<Value<'scope>>> {
        let [last, value] = self.last.get();
        if last == key.bits() && last != 0 {
            // SAFETY: it is still that of the entry with this key, as nothing was collected since.
            return Some(Some(unsafe { Value::from_bits(value) }));
        }
        if self.moved {
            return None;
        }
        let found = address(key).and_then(|at| self.find(at).ok()).map(|i| self.entries[i].value);
        if let Some(value) = found {
            self.last.set([key.bits(), value.bits()]);
        }
        Some(found)
    }

    #[inline]
    pub fn get(&mut self, key: Value<'scope>) -> Option<Value<'scope>> {
        let at = address(key)?;
        self.fresh();
        self.find(at).ok().map(|i| self.entries[i].value)
    }

    pub fn has(&mut self, key: Value<'scope>) -> bool {
        let Some(at) = address(key) else { return false };
        self.fresh();
        self.find(at).is_ok()
    }

    pub fn set(&mut self, mc: &Mutation<'scope>, key: Value<'scope>, value: Value<'scope>) {
        let Some(at) = address(key) else { return };
        self.fresh();
        self.last.set([0; 2]);
        Self::hold(mc, value);
        let place = match self.find(at) {
            Ok(i) => {
                self.entries[i].value = value;
                return;
            }
            // At most three of four are in use, so that searches end soon.
            Err(Some(i)) if (self.used + 1) * 4 <= self.entries.len() * 3 => i,
            Err(_) => {
                self.renew();
                self.find(at).expect_err("a new key").expect("an empty place")
            }
        };
        Self::hold(mc, key);
        self.entries[place] = Entry { key, value };
        self.used += 1;
    }

    pub fn delete(&mut self, key: Value<'scope>) -> bool {
        let Some(at) = address(key) else { return false };
        self.fresh();
        let Ok(i) = self.find(at) else { return false };
        self.empty(i);
        true
    }
}

#[derive(Debug)]
pub struct RegistryCell<'scope> {
    pub target: WeakTarget<'scope>,
    pub held: Value<'scope>,
    pub token: Option<WeakTarget<'scope>>,
}

unsafe impl Trace for RegistryCell<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.held.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.held.relocate(t);
    }
}

#[derive(Default)]
pub struct WeakState<'scope> {
    pub kept: Vec<Value<'scope>>,
    pub registries: Vec<Weak<'scope, ObjectBrand>>,
    pub scanned: u64,
}

unsafe impl Trace for WeakState<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.kept.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.kept.relocate(t);
    }
}

impl fmt::Debug for WeakState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakState").field("kept", &self.kept.len()).field("registries", &self.registries.len()).finish()
    }
}

impl<'scope> WeakState<'scope> {
    pub fn registry(&mut self, mc: &Mutation<'scope>, o: JsObject<'scope>) {
        self.registries.push(mc.weak::<ObjectBrand>(o));
    }
}

impl<'scope> crate::Scope<'scope, '_> {
    pub fn keep_during_job(&self, v: Value<'scope>) {
        self.context.weak.borrow_mut(self.mc).kept.push(v);
    }

    pub fn track_registry(&self, o: JsObject<'scope>) {
        self.context.weak.borrow_mut(self.mc).registry(self.mc, o);
    }

    pub(crate) fn finalization_due(&mut self) -> bool {
        let generation = self.mc.generation();
        let live: Vec<JsObject<'scope>> = {
            let mut w = self.context.weak.borrow_mut(self.mc);
            w.kept.clear();
            if w.scanned == generation {
                return false;
            }
            w.scanned = generation;
            let mut live = Vec::new();
            w.registries.retain(|r| self.mc.upgrade(r).map(|o| live.push(o)).is_some());
            live
        };
        let mut queued = false;
        for registry in live {
            let mut cleared = Vec::new();
            if let crate::ObjectKind::FinalizationRegistry { cells, .. } = &mut registry.borrow_mut(self.mc).kind {
                cells.retain(|c| {
                    let dead = c.target.is_cleared();
                    if dead {
                        cleared.push(c.held);
                    }
                    !dead
                });
                for c in cells.iter_mut() {
                    if c.token.as_ref().is_some_and(WeakTarget::is_cleared) {
                        c.token = None;
                    }
                }
            }
            for held in cleared {
                self.enqueue_job(crate::Job::Cleanup { registry, held });
                queued = true;
            }
        }
        queued
    }
}
