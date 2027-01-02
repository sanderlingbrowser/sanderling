use alloc::boxed::Box;
use alloc::vec::Vec;
use core::hash::{BuildHasher, BuildHasherDefault};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use rustc_hash::FxHasher;

use crate::{Collect, Error, GcSlot, Scope, ShapeRef, Slot, Value, ValueKind};

// Two entries in each set let different texts with the same table index coexist. A first visit
// records only a hash. Keep parsed data only after a second visit, and only in this realm.
const SETS: usize = 32;
const FIELDS: usize = 16;

#[derive(Collect, Default)]
#[collect(no_drop)]
pub(super) struct Records<'scope> {
    sets: [Set<'scope>; SETS],
}

#[derive(Collect, Default)]
#[collect(no_drop)]
struct Set<'scope> {
    hashes: [AtomicU64; 2],
    entries: [GcSlot<'scope, Record<'scope>>; 2],
    replace: AtomicBool,
}

#[derive(Collect)]
#[collect(no_drop)]
struct Record<'scope> {
    // Own just the bounded bytes. A short input string can be a view into a large buffer.
    #[collect(require_static)]
    text: Box<str>,
    shape: ShapeRef<'scope>,
    fields: Vec<Value<'scope>>,
}

pub enum JsonRecordProbe<'scope> {
    Hit(Value<'scope>),
    Repeated(RecordPlace<'scope>),
    Miss,
}

pub struct RecordPlace<'scope>(&'scope GcSlot<'scope, Record<'scope>>);

impl<'scope> RecordPlace<'scope> {
    /// Called after an ordinary parse has succeeded, before JS can access its result.
    pub fn remember(self, a: &Scope<'scope, '_>, text: &str, value: Value<'scope>) {
        // A duplicate key can overwrite a nested value with a primitive. Its original parse
        // still performed nested stack checks. Decline that syntax, even inside a quoted field.
        let Some((_, body)) = text.split_once('{') else { return };
        if body.bytes().any(|b| matches!(b, b'{' | b'[')) {
            return;
        }
        let Some(obj) = value.as_object() else { return };
        let props = obj.get().props();
        let Some(shape) = props.shape() else { return };
        if shape.is_empty() || shape.len() > FIELDS || shape.digit_keys() || !obj.elements().is_empty() {
            return;
        }
        let mut fields = Vec::with_capacity(shape.len());
        for i in 0..shape.len() {
            let Slot::Data(v) = props.slot(i) else { return };
            if !matches!(v.kind(), ValueKind::Null | ValueKind::Bool(_) | ValueKind::Number(_) | ValueKind::String(_)) {
                return;
            }
            fields.push(v);
        }
        self.0.set(a.mc.gc_scope(), Some(a.mc.alloc(Record { text: text.into(), shape, fields })));
    }
}

impl<'scope> Scope<'scope, '_> {
    /// Probe only short ASCII object texts. Always compare all bytes, including whitespace,
    /// before using the entry. A hash collision changes replacement behavior alone.
    pub fn json_record(&self, text: &crate::JsStr<'scope>) -> Result<JsonRecordProbe<'scope>, Error> {
        if text.len() > 256 || !text.unit_ascii()
            || text.as_bytes().iter().find(|&&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r')) != Some(&b'{')
        {
            return Ok(JsonRecordProbe::Miss);
        }
        let slot = &self.context.get().json_records;
        let records = slot.get().unwrap_or_else(|| {
            let new = self.mc.alloc(Records::default());
            slot.set(self.mc.gc_scope(), Some(new));
            new
        });
        let hash = BuildHasherDefault::<FxHasher>::default().hash_one(text.as_str());
        let index = usize::try_from(hash % SETS as u64).expect("a bounded table index");
        let set = &records.get().sets[index];
        let mark = hash | 1;
        for (tag, entry) in set.hashes.iter().zip(&set.entries) {
            if tag.load(Ordering::Relaxed) == mark {
                if let Some(record) = entry.get().filter(|record| record.text.as_ref() == text.as_str()) {
                    self.check_stack()?;
                    let obj = self.object_with(record.fields.len());
                    obj.fill(self.mc, record.shape, record.fields.iter().copied().map(Slot::Data));
                    return Ok(JsonRecordProbe::Hit(obj.into()));
                }
                return Ok(JsonRecordProbe::Repeated(RecordPlace(entry)));
            }
        }
        let next = usize::from(set.replace.fetch_xor(true, Ordering::Relaxed));
        set.hashes[next].store(mark, Ordering::Relaxed);
        Ok(JsonRecordProbe::Miss)
    }
}
