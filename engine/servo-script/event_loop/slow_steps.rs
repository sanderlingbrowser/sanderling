/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: finds out what makes a page stop for a moment.
//!
//! With the environment variable `SANDERLING_SLOW_STEPS` set to the name of a file, one line of
//! JSON is added to it for each step of the script thread that takes long. Steps can be part of
//! others, which end later and so come after them. Nothing about pages is in it.
//!
//! A page's process in the sandbox cannot open files, so the lines go to the error output then.

use std::fmt::Debug;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A shorter step is not worth a line.
const SLOW: Duration = Duration::from_millis(20);

/// Something that the script thread does until this is dropped.
pub(crate) struct Step<T: Debug> {
    name: T,
    /// `None` if nobody wants to know.
    started: Option<Instant>,
}

impl<T: Debug> Step<T> {
    pub(crate) fn new(name: T) -> Self {
        Self {
            name,
            started: file().map(|_| Instant::now()),
        }
    }
}

impl<T: Debug> Drop for Step<T> {
    fn drop(&mut self) {
        let Some(took) = self.started.map(|started| started.elapsed()) else {
            return;
        };
        if took < SLOW {
            return;
        }
        let Some(path) = file() else { return };
        let ended = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let line = format!(
            "{{\"ended\":{:.3},\"ms\":{:.1},\"thread\":\"{}\",\"step\":\"{}\"}}\n",
            ended.as_secs_f64(),
            took.as_secs_f64() * 1e3,
            std::thread::current()
                .name()
                .unwrap_or_default()
                .split(':')
                .next()
                .unwrap_or_default(),
            format!("{:?}", self.name).replace('"', ""),
        );
        let written = File::options()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if written.is_err() {
            eprint!("{line}");
        }
    }
}

fn file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("SANDERLING_SLOW_STEPS").map(PathBuf::from))
        .as_ref()
}
