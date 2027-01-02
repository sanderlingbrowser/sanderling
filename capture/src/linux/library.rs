//! Libraries of the system that are looked for when they are needed, so that Sanderling also
//! starts where they are missing.

use libloading::Library;

/// Opens the first of these that is there, for as long as the program runs.
///
/// # Safety
/// Loading them must have no effects that matter.
pub unsafe fn open(names: &[&str]) -> Option<&'static Library> {
    // SAFETY: see above.
    let library = names
        .iter()
        .find_map(|name| unsafe { Library::new(name) }.ok())?;
    Some(Box::leak(Box::new(library)))
}

/// Declares a structure `Functions` of functions in such libraries, and how to find them.
macro_rules! functions {
    ($($name:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Functions { $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)* }

        impl Functions {
            /// Safety: the functions must have these types.
            unsafe fn find(libraries: &[&'static libloading::Library]) -> Option<Self> {
                Some(Self {
                    $($name: libraries.iter().find_map(|library| {
                        let name = concat!(stringify!($name), "\0").as_bytes();
                        // SAFETY: see above.
                        unsafe { library.get(name) }.ok().map(|found| *found)
                    })?,)*
                })
            }
        }
    };
}

pub(crate) use functions;
