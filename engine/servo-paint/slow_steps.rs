/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: with the environment variable `SANDERLING_SLOW_STEPS`, tells on the error
//! output when the painter gets, shows and draws pages, in lines like those of the script thread's
//! `slow_steps`. Nothing about the pages is in them.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A faster drawing is not worth a line.
const SLOW: Duration = Duration::from_millis(20);

fn is_on() -> bool {
    static IS_ON: OnceLock<bool> = OnceLock::new();
    *IS_ON.get_or_init(|| std::env::var_os("SANDERLING_SLOW_STEPS").is_some())
}

/// Something that happens in a moment.
pub(crate) fn tell(step: &str) {
    if is_on() {
        write(step, Duration::ZERO);
    }
}

pub(crate) fn tell_if_slow(step: &str, since: Instant) {
    let took = since.elapsed();
    if took >= SLOW && is_on() {
        write(step, took);
    }
}

fn write(step: &str, took: Duration) {
    let ended = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    eprintln!(
        "{{\"ended\":{:.3},\"ms\":{:.1},\"thread\":\"Painter\",\"step\":\"{step}\"}}",
        ended.as_secs_f64(),
        took.as_secs_f64() * 1e3,
    );
}
