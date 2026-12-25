//! Sanderling: the settings of the style engine for page processes. They are not part of Servo's
//! preferences: the browser sets them in its own memory, with `stylo_static_prefs::set_pref!`.

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use stylo_static_prefs::{BOOLS, INTEGERS};

/// The values of all settings, in the order of the style engine. Both processes run the same
/// program, so it is the same order.
#[derive(Deserialize, Serialize)]
pub struct StyleSettings {
    switches: Vec<bool>,
    numbers: Vec<i32>,
}

impl StyleSettings {
    /// Those of this process.
    pub fn current() -> Self {
        Self {
            switches: BOOLS.iter().map(|it| it.load(Ordering::Relaxed)).collect(),
            numbers: INTEGERS.iter().map(|it| it.load(Ordering::Relaxed)).collect(),
        }
    }

    /// Makes them those of this process. To be called before anything reads a style sheet.
    pub fn apply(&self) {
        for (switch, value) in BOOLS.iter().zip(&self.switches) {
            switch.store(*value, Ordering::Relaxed);
        }
        for (number, value) in INTEGERS.iter().zip(&self.numbers) {
            number.store(*value, Ordering::Relaxed);
        }
    }
}
