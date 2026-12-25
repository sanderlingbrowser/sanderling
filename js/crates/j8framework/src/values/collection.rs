//! The entries of Map, Set, WeakMap and WeakSet.

use super::object::{JsObject, ObjectData, ObjectKind};
use crate::ValueKind;
use crate::{Mutation, ScopeLocal};
use crate::Value;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::hash::{Hash, Hasher};

/// Where the entry with a key is, and that key's hash, so that the table grows without a look at the keys.
#[derive(Clone, Copy, Debug)]
struct Place {
    hash: u32,
    at: u32,
}

#[derive(Debug, Default)]
struct Index(hashbrown::HashTable<Place>);

impl Index {
    /// Keys that are the same have the same hash. That of objects and symbols is of their address, which a collection may change.
    fn hash(key: Value<'_>) -> u32 {
        let mut h = rustc_hash::FxHasher::default();
        match key.kind() {
            ValueKind::Number(x) => h.write_u64(if x.is_nan() { f64::NAN } else { x + 0.0 }.to_bits()),
            ValueKind::String(s) => h.write(s.as_bytes()),
            ValueKind::BigInt(b) => b.0.hash(&mut h),
            ValueKind::Symbol(s) => h.write_usize(ScopeLocal::as_ptr(s) as usize),
            ValueKind::Object(o) => h.write_usize(ScopeLocal::as_ptr(o).cast::<u8>() as usize),
            ValueKind::Bool(b) => h.write_u8(b.into()),
            ValueKind::Null => h.write_u8(2),
            ValueKind::Undefined | ValueKind::Uninit => h.write_u8(3),
        }
        let h = h.finish();
        #[expect(clippy::cast_possible_truncation, reason = "both halves are in it")]
        let both = (h ^ h >> 32) as u32;
        both
    }

    /// The table takes some of a hash's upper bits.
    fn spread(hash: u32) -> u64 {
        u64::from(hash) << 32 | u64::from(hash)
    }

    fn same<'scope>(a: Value<'scope>, b: Value<'scope>) -> bool {
        match (a.kind(), b.kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => a == b || a.is_nan() && b.is_nan(),
            _ => a == b,
        }
    }

    fn insert(&mut self, place: Place) {
        self.0.insert_unique(Self::spread(place.hash), place, |p| Self::spread(p.hash));
    }

    /// The entry of the table for the `at`th one.
    fn of(&mut self, place: Place) -> Option<hashbrown::hash_table::OccupiedEntry<'_, Place>> {
        self.0.find_entry(Self::spread(place.hash), |p| p.at == place.at).ok()
    }
}

/// Entries are kept in insertion order with deleted ones left as holes, so positions stay put for iterators; once holes are
/// at least half of them (and more than [`COMPACT_MIN`]) they are compacted. Iterators keep up through eras: an iterator
/// (or a running forEach) holds the era current when it last looked, and a compaction or clear closes the current era with
/// the [`Shift`] it made and links it to the next one. An iterator then walks the chain on its next step, shifting its position.
/// Eras nobody holds any more are garbage: only iterators point at old ones.
#[derive(Debug)]
pub struct Collection<'scope> {
    entries: Vec<Option<(Value<'scope>, Value<'scope>)>>,
    index: crate::Static<Index>,
    pub size: usize,
    pub weak: bool,
    /// Here and not behind another address, as each is one more to wait for. The collection is boxed. It stays empty unless `weak`.
    table: crate::WeakTable<'scope>,
    era: Option<JsObject<'scope>>,
}

/// Fewer holes than this are never compacted (small collections churn without moving anything).
const COMPACT_MIN: usize = 16;

/// What closing an era did to entry positions.
#[derive(Debug, Default)]
pub enum Shift {
    /// The era is still current
    #[default]
    Open,
    /// Every entry was removed
    Cleared,
    /// The holes at these positions (ascending) were compacted away
    Removed(Box<[u32]>),
}

impl Shift {
    /// Where position `i` (the next one to look at) is after this shift.
    fn apply(&self, i: usize) -> usize {
        match self {
            Shift::Open => i,
            Shift::Cleared => 0,
            Shift::Removed(gone) => i - gone.partition_point(|&g| (g as usize) < i),
        }
    }
}

unsafe impl crate::Trace for Collection<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.entries.trace(t);
        self.era.trace(t);
        self.table.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        crate::Trace::relocate(&mut self.era, t);
        self.table.relocate(t);
        for (i, entry) in self.entries.iter_mut().enumerate() {
            let Some((k, v)) = entry else { continue };
            let old = matches!(k.kind(), ValueKind::Object(_) | ValueKind::Symbol(_)).then(|| Index::hash(*k));
            crate::Trace::relocate(k, t);
            crate::Trace::relocate(v, t);
            if let Some(old) = old {
                let hash = Index::hash(*k);
                let at = Self::place(i);
                if hash != old
                    && let Some(entry) = self.index.0.of(Place { hash: old, at })
                {
                    entry.remove();
                    self.index.0.insert(Place { hash, at });
                }
            }
        }
    }
}

impl Collection<'_> {
    pub(crate) const TABLE: usize = core::mem::offset_of!(Self, table);
}

impl<'scope> Collection<'scope> {
    pub fn new(weak: bool) -> Self {
        Self { entries: Vec::new(), index: crate::Static(Index::default()), size: 0, weak, table: crate::WeakTable::default(), era: None }
    }

    /// The table of a weak collection, to look at.
    #[inline]
    pub fn weak_entries(&self) -> Option<&crate::WeakTable<'scope>> {
        self.weak.then_some(&self.table)
    }

    pub fn weak_table(&mut self) -> Option<&mut crate::WeakTable<'scope>> {
        self.weak.then_some(&mut self.table)
    }

    pub fn entries(&self) -> &[Option<(Value<'scope>, Value<'scope>)>] {
        &self.entries
    }

    /// What a place says for entry `i`.
    fn place(i: usize) -> u32 {
        u32::try_from(i).expect("fewer than 2^32 entries")
    }

    fn find(&self, hash: u32, key: Value<'scope>) -> Option<usize> {
        let same = |p: &Place| p.hash == hash && self.entries[p.at as usize].is_some_and(|(k, _)| Index::same(k, key));
        self.index.0.0.find(Index::spread(hash), same).map(|p| p.at as usize)
    }

    pub fn get(&self, key: Value<'scope>) -> Option<Value<'scope>> {
        self.entries[self.find(Index::hash(key), key)?].map(|(_, v)| v)
    }

    pub fn has(&self, key: Value<'scope>) -> bool {
        self.find(Index::hash(key), key).is_some()
    }

    /// `key` as it is kept: -0 as 0.
    fn key(key: Value<'scope>) -> Value<'scope> {
        match key.kind() {
            ValueKind::Number(x) => Value::Number(x + 0.0),
            _ => key,
        }
    }

    /// Adds `key` to a set.
    pub fn add(&mut self, key: Value<'scope>) {
        let key = Self::key(key);
        self.set(key, key);
    }

    pub fn set(&mut self, key: Value<'scope>, value: Value<'scope>) {
        let key = Self::key(key);
        let hash = Index::hash(key);
        if let Some(i) = self.find(hash, key) {
            self.entries[i] = Some((key, value));
            return;
        }
        self.index.0.insert(Place { hash, at: Self::place(self.entries.len()) });
        self.entries.push(Some((key, value)));
        self.size += 1;
    }

    pub fn delete(&mut self, mc: &Mutation<'scope>, key: Value<'scope>) -> bool {
        let hash = Index::hash(key);
        let Some(i) = self.find(hash, key) else { return false };
        if let Some(entry) = self.index.0.of(Place { hash, at: Self::place(i) }) {
            entry.remove();
        }
        self.entries[i] = None;
        self.size -= 1;
        let holes = self.entries.len() - self.size;
        if holes > COMPACT_MIN && holes * 2 >= self.entries.len() {
            self.compact(mc);
        }
        true
    }

    pub fn clear(&mut self, mc: &Mutation<'scope>) {
        self.close_era(mc, Shift::Cleared);
        self.entries = Vec::new();
        self.index.0 = Index::default();
        self.size = 0;
    }

    fn compact(&mut self, mc: &Mutation<'scope>) {
        if self.era.is_some() {
            let gone = self.entries.iter().enumerate().filter(|(_, e)| e.is_none()).map(|(i, _)| u32::try_from(i).unwrap_or(u32::MAX)).collect();
            self.close_era(mc, Shift::Removed(gone));
        }
        // Where each entry goes: down by the holes before it.
        let mut holes = 0;
        let mut down = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            down.push(holes);
            holes += u32::from(entry.is_none());
        }
        for place in self.index.0.0.iter_mut() {
            place.at -= down[place.at as usize];
        }
        self.entries.retain(Option::is_some);
        if self.entries.capacity() > 4 * self.entries.len().max(COMPACT_MIN) {
            self.entries.shrink_to(2 * self.entries.len());
            self.index.0.0.shrink_to(2 * self.entries.len(), |p| Index::spread(p.hash));
        }
    }

    /// Close the current era (if an iterator ever took one) with `shift` and open the next.
    fn close_era(&mut self, mc: &Mutation<'scope>, shift: Shift) {
        let Some(era) = self.era else { return };
        let next = Self::new_era(mc);
        era.borrow_mut(mc).kind = ObjectKind::CollectionEra { shift, next: Some(next) };
        self.era = Some(next);
    }

    fn new_era(mc: &Mutation<'scope>) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::CollectionEra { shift: Shift::Open, next: None }, ..ObjectData::default() }.alloc(mc)
    }

    /// The current era, for an iterator or forEach starting now.
    pub fn era(&mut self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        *self.era.get_or_insert_with(|| Self::new_era(mc))
    }

    /// Follow `era` to the current one, shifting position `i` (the next one to look at) through every compaction or clear since.
    pub fn catch_up(mut era: JsObject<'scope>, mut i: usize) -> (JsObject<'scope>, usize) {
        loop {
            let next = match &era.borrow().kind {
                ObjectKind::CollectionEra { shift, next: Some(next) } => {
                    i = shift.apply(i);
                    *next
                }
                _ => return (era, i),
            };
            era = next;
        }
    }
}
