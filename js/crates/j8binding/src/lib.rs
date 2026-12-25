extern crate alloc;

mod buffer;
mod class;
mod convert;
mod handles;
mod module;

pub use buffer::{ArrayBuffer, BufferRef, Shared, Transfer};
pub use class::{Class, ClassHandle, Member, Object};
pub use convert::{FromJs, IntoJs, Rest, This};
#[cfg(feature = "json")]
pub use handles::Json;
pub use handles::{Bytes, Function, Promise};
pub use module::{Install, Module};

#[doc(hidden)]
pub use class::Glue;
#[doc(hidden)]
pub use j8framework as frame;
pub use j8framework::{Backing, External, SharedMemory};
