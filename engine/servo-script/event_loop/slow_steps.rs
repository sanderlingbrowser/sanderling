/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: finds out what makes a page stop for a moment.
//!
//! With the environment variable `SANDERLING_SLOW_STEPS` set to the name of a file, one line of
//! JSON is added to it for each step of the script thread that takes long. Steps can be part of
//! others, which end later and so come after them. Nothing about pages is in it.
//!
//! The developer tools record all steps, see [`super::recording`].
//!
//! A page's process in the sandbox cannot open files, so the lines go to the error output then.

use std::cell::Cell;
use std::fmt::Debug;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use js::rust::sampling;

use crate::event_loop::recording::{self, Kind};

/// A shorter step is not worth a line.
const SLOW: Duration = Duration::from_millis(20);
/// Nor is a shorter wait, or a shorter round of all that was waiting: a page that is slow anyway
/// would fill the log with them. Together they leave no gap in the log that nobody can explain.
const LONG: Duration = Duration::from_millis(60);

/// Who wants to know of this thread's steps, as bits, so that a step looks at one place only.
const LOG: u8 = 1;
const RECORDING: u8 = 2;
/// The variable has not been looked at.
const NOT_KNOWN: u8 = 4;

thread_local! {
    static WATCHERS: Cell<u8> = const { Cell::new(NOT_KNOWN) };
}

#[inline]
fn watchers() -> u8 {
    let watchers = WATCHERS.get();
    if watchers & NOT_KNOWN == 0 {
        return watchers;
    }
    find_out()
}

#[cold]
fn find_out() -> u8 {
    let log = if file().is_some() { LOG } else { 0 };
    WATCHERS.set(WATCHERS.get() & RECORDING | log);
    WATCHERS.get()
}

#[inline]
pub(crate) fn is_recording() -> bool {
    WATCHERS.get() & RECORDING != 0
}

pub(crate) fn set_recording(is_on: bool) {
    if is_on {
        js::gc::report_collections(note_collection);
    }
    let others = WATCHERS.get() & !RECORDING;
    WATCHERS.set(others | if is_on { RECORDING } else { 0 });
}

/// The names of the two steps that say nothing about what the thread does: one is the wait for
/// something to do, the other all that is done until the next one.
const WAIT: &str = "\"wait for something to do\"";
const ROUND: &str = "\"round of the event loop\"";

fn kind_of(name: &str) -> Kind {
    match name {
        "layout" => Kind::Layout,
        "update of the rendering" | "animation frame callback" => Kind::Frame,
        "microtasks" => Kind::Microtasks,
        _ if name.starts_with("garbage collection") => Kind::Collection,
        // The categories of tasks are written like this.
        _ if name.starts_with(|first: char| first.is_ascii_uppercase()) => Kind::Task,
        _ => Kind::Other,
    }
}

/// Something that the script thread does until this is dropped.
pub(crate) struct Step<T: Debug> {
    name: T,
    /// `None` if nobody wants to know.
    started: Option<Instant>,
    /// Only a step that takes this long gets a line.
    slow: Duration,
}

impl<T: Debug> Step<T> {
    pub(crate) fn new(name: T) -> Self {
        let watchers = watchers();
        if watchers & RECORDING != 0 {
            sampling::turn(true);
        }
        Self {
            name,
            started: (watchers != 0).then(Instant::now),
            slow: SLOW,
        }
    }

    /// For what often takes a little longer without anything being wrong.
    pub(crate) fn long(name: T) -> Self {
        let mut step = Self::new(name);
        step.slow = LONG;
        step
    }
}

impl<T: Debug> Drop for Step<T> {
    fn drop(&mut self) {
        let Some(started) = self.started else {
            return;
        };
        let (watchers, took) = (watchers(), started.elapsed());
        if watchers & LOG != 0 && took >= self.slow {
            write(&self.name, took);
        }
        if watchers & RECORDING != 0 {
            let name = format!("{:?}", self.name);
            sampling::turn(name != ROUND);
            if name != ROUND && name != WAIT {
                let name = name.trim_matches('"');
                recording::add(kind_of(name), name, "", started);
            }
        }
    }
}

/// The JavaScript engine also collects garbage by itself, in the middle of any other step.
fn note_collection(marking: Duration, sweeping: Duration) {
    let took = marking + sweeping;
    if is_recording() && let Some(started) = Instant::now().checked_sub(took) {
        let detail = format!("{:.1} ms of it marking", marking.as_secs_f64() * 1e3);
        recording::add(Kind::Collection, "garbage collection", &detail, started);
    }
    if watchers() & LOG != 0 && took >= SLOW {
        let name = format!("collection by the engine, {marking:.0?} of it marking");
        write(&name, took);
    }
}

fn write(name: &impl Debug, took: Duration) {
    if let Some(path) = file() {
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
            format!("{name:?}").replace('"', ""),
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
    FILE.get_or_init(|| {
        let file = std::env::var_os("SANDERLING_SLOW_STEPS").map(PathBuf::from);
        if file.is_some() {
            js::gc::report_collections(note_collection);
        }
        file
    })
    .as_ref()
}
