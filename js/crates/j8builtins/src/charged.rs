//! Lists a builtin builds in Rust as it walks a string (its matches, the places a pattern occurs, the pieces of a split) grow with the string, not
//! with the heap: a short pattern over a long string can ask for gigabytes before the builtin has anything to return. [`Charged`] counts such a
//! list in the heap's use as it grows, and refuses it once the heap's limit cannot take more, so the builtin throws instead of the process running
//! out of memory.

use alloc::vec::Vec;
use core::ops::Deref;

use j8framework::{Error, ErrorKind, ExternalCharge, Scope};

/// How many bytes the items of a list may own of their own (counted after they are made) before they are charged.
const SLACK: usize = 64 << 10;

/// The heap's limit could not take more of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused;

impl Refused {
    /// The error for an array that could not be made this long.
    pub(crate) fn array(a: &Scope<'_, '_>) -> Error {
        a.throw(ErrorKind::Range, "Invalid array length")
    }

    /// The error for a string that could not be made (its parts could not be held).
    pub(crate) fn string(a: &Scope<'_, '_>) -> Error {
        a.string_too_long()
    }
}

/// A list built outside the heap whose bytes are charged to the heap while it lives (see the module). The charge goes with the list: it is given
/// back when the list is dropped, also when the builtin throws or the isolate terminates.
pub(crate) struct Charged<T> {
    items: Vec<T>,
    charge: Option<ExternalCharge>,
    /// Bytes the items own that are not charged yet.
    owed: usize,
}

impl<T> Charged<T> {
    pub(crate) const fn new() -> Self {
        Self { items: Vec::new(), charge: None, owed: 0 }
    }

    /// Adds `item`, which owns `owns` bytes of its own outside the heap. Room for more items is charged before it is taken (the list doubles), and
    /// what the items own is charged once it adds up; either is refused when the heap is at its limit.
    pub(crate) fn push(&mut self, a: &Scope<'_, '_>, item: T, owns: usize) -> Result<(), Refused> {
        self.owed = self.owed.saturating_add(owns);
        if self.items.len() == self.items.capacity() {
            let more = self.items.capacity().max(16);
            self.charge(a, more.saturating_mul(core::mem::size_of::<T>()).saturating_add(self.owed))?;
            self.items.reserve_exact(more);
        } else if self.owed >= SLACK {
            self.charge(a, self.owed)?;
        }
        self.items.push(item);
        Ok(())
    }

    fn charge(&mut self, a: &Scope<'_, '_>, bytes: usize) -> Result<(), Refused> {
        let more = a.try_charge_external(bytes).ok_or(Refused)?;
        match &mut self.charge {
            Some(charge) => charge.merge(more),
            None => self.charge = Some(more),
        }
        self.owed = 0;
        Ok(())
    }

    /// The items, and the charge to keep until they are gone (into the heap, where they are counted on their own).
    pub(crate) fn into_parts(self) -> (Vec<T>, Option<ExternalCharge>) {
        (self.items, self.charge)
    }
}

impl<T> Deref for Charged<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.items
    }
}
