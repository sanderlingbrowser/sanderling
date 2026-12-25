//! Machine code: from the graph of `j8ir` through mliruno; and the memory it lies in. No other crate of j8 knows registers,
//! instructions or mliruno.

extern crate alloc;

#[cfg(all(windows, target_arch = "x86_64"))]
#[macro_export]
#[doc(hidden)]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "sysv64" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "sysv64" fn($($p),*) -> $ret };
    (fn($($p:ty),* $(,)?) -> $ret:ty) => { extern "sysv64" fn($($p),*) -> $ret };
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
#[macro_export]
#[doc(hidden)]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "C" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "C" fn($($p),*) -> $ret };
    (fn($($p:ty),* $(,)?) -> $ret:ty) => { extern "C" fn($($p),*) -> $ret };
}

mod arena;
mod codegen;
mod lower;
mod native;

pub use arena::{Arena, Trampolines};
pub use codegen::*;
pub use lower::Host;
pub use native::NativeBackend;
