//! The push service of Sanderling. Websites send it encrypted messages for a browser, and it passes
//! them on, now or when the browser is there again. See README.md.

pub mod rules;
#[cfg(target_arch = "wasm32")]
mod service;
