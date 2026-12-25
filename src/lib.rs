//! Pieces shared by the browser, its benchmark and its tests.

/// What the browser is called, wherever people see it.
pub const NAME: &str = "Sanderling";

use std::sync::atomic::{AtomicBool, Ordering};

pub mod ad_block;
pub mod bench;
pub mod crashes;
pub mod downloads;
pub mod extensions;
pub mod identity;
pub mod local_network;
pub mod measure;
pub mod memory;
pub mod pop_ups;
#[cfg(windows)]
pub mod processes;

static IS_PRIVATE: AtomicBool = AtomicBool::new(false);

/// Whether this process has only private windows.
pub fn is_private() -> bool {
    IS_PRIVATE.load(Ordering::Relaxed)
}

/// Makes this process a private one. Call this before anything else has started.
pub fn make_private() {
    IS_PRIVATE.store(true, Ordering::Relaxed);
}
