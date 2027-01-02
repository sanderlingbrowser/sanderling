extern crate alloc;

extern crate self as j8framework;

mod backing;
mod runtime;
mod semantics;
mod storage;
mod values;

pub use backing::wait_async::WaitsBell;
pub use backing::{Backing, External, SharedBytes, SharedMemory, WaitResult, keep_buffers};
pub use j8macros::heap;
pub use j8taskqueue::Quota;
pub use paragc;
pub use paragc::{ExternalCharge, fetch_ahead};
pub use runtime::*;
pub use semantics::*;
pub use storage::*;
pub use values::*;
