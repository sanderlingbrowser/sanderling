//! Loads every test page in the real browser and fails if one breaks, gets slow or gets heavy.
//!
//! The limits only mean something for an optimised build: `cargo test --release`.
//! They are there to catch a page load going badly wrong. Use the `bench` program to see
//! smaller changes.

use std::path::Path;

use sanderling::bench::{self, PAGES, Server};

const MIB: u64 = 1024 * 1024;

const MAX_LOAD_MS: f64 = 3000.0;
const MAX_PRIVATE_BYTES: u64 = 600 * MIB;

#[test]
fn pages_load_within_limits() {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let server = Server::start().unwrap();
    for page in PAGES {
        let result = bench::measure_page(browser, &server, page).unwrap();
        if cfg!(debug_assertions) {
            continue;
        }
        assert!(
            result.load_ms <= MAX_LOAD_MS,
            "{} took {:.0} ms to load",
            page.name,
            result.load_ms
        );
        assert!(
            result.memory.private_bytes <= MAX_PRIVATE_BYTES,
            "{} used {} MiB",
            page.name,
            result.memory.private_bytes / MIB
        );
    }
}
