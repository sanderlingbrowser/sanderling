//! The GC heap and what lies in it: cells, shapes, value stores, weak references.

mod gc;
mod handle;
mod image;
mod layout;
mod lazy;
pub(crate) mod shape;
mod store;
mod weak;

pub use gc::{
    Brand, CellExt, CellMut, CellRef, Collect, Cow, Erased, GcCell, GcQueue, GcScope, Handle, HandleSlot, Heap, IsoCell, Mutable, Mutation, ScopeGlobal, ScopeLocal, Slot as GcSlot, Static, Tlab,
    Trace, Tracer, ValueCell, Weak, WordSlot, gc_from_raw,
};
pub(crate) use gc::{erase, rebrand, rebrand_ref};
pub use handle::{ContextBrand, ValueBrand};
pub use image::{Form, Image, ImageKind};
pub use layout::Layout;
pub use lazy::Lazy;
pub use shape::{Attrs, Dict, Props, Root, Shape, ShapeBrand, ShapeKey, ShapeMarks, ShapeRef};
pub use store::{ElementRun, Store, StorePath, ValueArray};
pub(crate) use store::{INDEXED_STAMP, bump_indexed, indexed_stamp};
pub use weak::{ObjectBrand, RegistryCell, SymbolBrand, WeakState, WeakTable, WeakTarget};

/// Has the memory at `at` on its way to the processor, which goes on without it. Any address will do.
#[inline]
pub(crate) fn ahead(at: *const u8) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: this does not access memory.
    unsafe {
        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(at.cast());
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("prfm pldl1keep, [{at}]", at = in(reg) at, options(nostack, readonly, preserves_flags));
    }
    #[cfg(not(any(target_arch = "x86_64", all(target_arch = "aarch64", not(miri)))))]
    let _ = at;
}
