//! The GC heap and what lies in it: cells, shapes, value stores, weak references.

mod gc;
mod handle;
mod image;
mod layout;
mod lazy;
mod shape;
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
pub use shape::{Attrs, Dict, Props, Root, Shape, ShapeBrand, ShapeKey, ShapeRef};
pub use store::{ElementRun, Store, StorePath, ValueArray};
pub(crate) use store::{bump_indexed, indexed_stamp};
pub use weak::{ObjectBrand, RegistryCell, SymbolBrand, WeakState, WeakTable, WeakTarget};
