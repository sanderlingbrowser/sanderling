extern crate alloc;

extern crate self as j8framework;

mod backing;
mod runtime;
mod semantics;
mod storage;
mod values;

pub use backing::{Backing, External, SharedMemory, WaitResult};
pub use j8macros::heap;
pub use j8taskqueue::Quota;
pub use paragc;
pub use paragc::ExternalCharge;
pub use runtime::*;
pub use semantics::*;
pub use storage::*;
pub use values::*;
