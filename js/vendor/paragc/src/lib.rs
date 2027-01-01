#![doc = include_str!("../README.md")]
extern crate self as paragc;

#[cfg(all(feature = "whole", feature = "crossheap"))]
compile_error!("a cross-heap takes objects in with young collections, which `whole` does without");

mod handle;
mod heap;
mod layout;
mod mark;
#[cfg(crossheap)]
mod shm;
mod sweep;
mod sync;

pub use handle::{Brand, Far, Handle, HandleSlot, RAW_TAG, ScopeGlobal, ScopeLocal, Slot, WORD_PAYLOAD, WORD_POINTER_MIN, Weak, WeakId, WordSlot, word_pointer};
#[cfg(crossheap)]
pub use handle::{CrossHeapBrand, CrossHeapGlobal, CrossHeapLocal, CrossHeapRef, CrossHeapSlot, CrossHeapWeak, EdgeMap, SIGNATURE_BYTES, Shared, Signature};
pub use heap::{AllocError, CollectionKind, EachInPlace, ExternalCharge, GroupMember, Heap, Places, Scope, Stats, Tlab, Words, YoungEvacuation, report_collections};
#[cfg(crossheap)]
pub use heap::{CrossHeap, CrossHeapScope, CrossHeapStats, HeapDead};
pub use layout::{BLOCK, MAX_OBJECT, fetch_ahead};
/// The bytes from what the first word of a handle's entry points to, to the object.
pub const HANDLE_TO_DATA: usize = layout::HEADER;
pub use mark::{Ephemerons, Trace, Tracer, WeakEdge};
pub use paragc_macros::{Shared, Trace};
#[cfg(crossheap)]
pub use shm::CrossHeapSpace;
