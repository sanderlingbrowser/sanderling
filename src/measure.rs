//! The result of one measured page load, passed from the browser to the benchmark as JSON.

use serde::{Deserialize, Serialize};

use crate::memory::Memory;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Measurement {
    pub url: String,
    pub title: Option<String>,
    /// From the start of `main` to the moment the page was requested.
    pub startup_ms: f64,
    /// From the page being requested to the page and everything in it having loaded.
    pub load_ms: f64,
    /// Taken after the page has loaded and been left alone for `SETTLE`.
    pub memory: Memory,
}
