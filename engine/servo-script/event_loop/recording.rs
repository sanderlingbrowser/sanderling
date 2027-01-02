/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: records what the thread of a page does, for the browser's developer tools.
//!
//! The steps come from [`super::slow_steps`], and what is inside of them from [`note`]. While nobody
//! records, each costs one look at a flag of the thread. Only the scripts in the inspector's world
//! can start a recording and get it ([`RECORD_FUNCTION`]). It covers all pages of the thread, which
//! are of one site.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use js::context::JSContext as SafeJSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::{CallArgs, JSContext as RawJSContext, JSGCParamKey};
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::sampling;
use js::rust::wrappers2::JS_GetGCParameter;
use rustc_hash::FxHashMap;
use serde::Serialize;
use servo_base::cross_process_instant::CrossProcessInstant;

use crate::event_loop::slow_steps;

/// After so many the oldest are forgotten.
const MOST_ENTRIES: usize = 200_000;
/// Different names and addresses. A page can make up as many as it likes.
const MOST_TEXTS: usize = 20_000;
const LONGEST_TEXT: usize = 300;
/// A recording that nobody ends ends by itself. What there is by then can still be had.
const LONGEST: Duration = Duration::from_secs(600);

/// The numbers are what `src/inspect/performance.rs` knows them by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Task = 0,
    Script = 1,
    Timer = 2,
    Event = 3,
    Layout = 4,
    Frame = 5,
    Collection = 6,
    Microtasks = 7,
    /// From `performance.mark()`.
    Mark = 8,
    /// From `performance.measure()`.
    Measure = 9,
    /// Something in the life of the page, without a length.
    Moment = 10,
    Other = 11,
}

/// Times are microseconds since the start of the recording.
struct Entry {
    kind: Kind,
    name: u32,
    detail: u32,
    start: u32,
    length: u32,
}

/// Each text once. The first is empty, and stands for all that find no room.
struct Texts {
    all: Vec<String>,
    places: FxHashMap<String, u32>,
}

impl Texts {
    fn new() -> Self {
        Self {
            all: vec![String::new()],
            places: FxHashMap::from_iter([(String::new(), 0)]),
        }
    }

    fn place(&mut self, text: &str) -> u32 {
        let text = &text[..text.floor_char_boundary(LONGEST_TEXT)];
        if let Some(place) = self.places.get(text) {
            return *place;
        }
        if self.all.len() >= MOST_TEXTS {
            return 0;
        }
        let place = self.all.len() as u32;
        self.all.push(text.to_owned());
        self.places.insert(text.to_owned(), place);
        place
    }
}

struct Recording {
    started: Instant,
    /// The same moment for the times that pages see.
    started_for_pages: CrossProcessInstant,
    /// The same in microseconds since 1970.
    started_at: u64,
    has_profile: bool,
    entries: VecDeque<Entry>,
    lost: u32,
    texts: Texts,
}

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
    /// Whether it was started for a profile only.
    static IS_FOR_PROFILER: Cell<bool> = const { Cell::new(false) };
}

fn micros(time: Duration) -> u32 {
    u32::try_from(time.as_micros()).unwrap_or(u32::MAX)
}

impl Recording {
    fn add(&mut self, kind: Kind, name: &str, detail: &str, start: u32, length: u32) {
        if self.entries.len() >= MOST_ENTRIES {
            self.entries.pop_front();
            self.lost += 1;
        }
        let (name, detail) = (self.texts.place(name), self.texts.place(detail));
        self.entries.push_back(Entry {
            kind,
            name,
            detail,
            start,
            length,
        });
    }

    fn time_of(&self, moment: CrossProcessInstant) -> u32 {
        let time = (moment - self.started_for_pages).whole_microseconds();
        time.clamp(0, u32::MAX.into()) as u32
    }
}

/// Adds something that ends now.
pub(crate) fn add(kind: Kind, name: &str, detail: &str, started: Instant) {
    RECORDING.with_borrow_mut(|recording| {
        let Some(recording) = recording else { return };
        if recording.started.elapsed() > LONGEST {
            slow_steps::set_recording(false);
            return;
        }
        // What began earlier counts from the start of the recording.
        let start = started.saturating_duration_since(recording.started);
        let length = started.max(recording.started).elapsed();
        recording.add(kind, name, detail, micros(start), micros(length));
    });
}

/// Something that the thread does until this is dropped.
pub(crate) struct Note {
    kind: Kind,
    name: String,
    detail: String,
    started: Instant,
}

impl Drop for Note {
    fn drop(&mut self) {
        add(self.kind, &self.name, &self.detail, self.started);
    }
}

/// `text` gives the name and what else is worth knowing. It is only called while somebody records.
#[inline]
#[must_use = "it ends when it is dropped"]
pub(crate) fn note(kind: Kind, text: impl FnOnce() -> (String, String)) -> Option<Note> {
    slow_steps::is_recording().then(|| {
        let (name, detail) = text();
        Note {
            kind,
            name,
            detail,
            started: Instant::now(),
        }
    })
}

/// Something that has no length.
#[inline]
pub(crate) fn moment(kind: Kind, name: impl FnOnce() -> String) {
    if slow_steps::is_recording() {
        add(kind, &name(), "", Instant::now());
    }
}

/// Something that the page or the painter says the time of.
#[inline]
pub(crate) fn between(
    kind: Kind,
    name: impl FnOnce() -> String,
    start: CrossProcessInstant,
    end: CrossProcessInstant,
) {
    if slow_steps::is_recording() {
        // This may need the engine, which may collect garbage, and that is recorded too.
        let name = name();
        RECORDING.with_borrow_mut(|recording| {
            let Some(recording) = recording else { return };
            let (start, end) = (recording.time_of(start), recording.time_of(end));
            recording.add(kind, &name, "", start, end.saturating_sub(start));
        });
    }
}

fn start(has_profile: bool) -> bool {
    stop();
    let has_profile = has_profile && sampling::start();
    RECORDING.set(Some(Recording {
        started: Instant::now(),
        started_for_pages: CrossProcessInstant::now(),
        started_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_micros() as u64),
        has_profile,
        entries: VecDeque::new(),
        lost: 0,
        texts: Texts::new(),
    }));
    slow_steps::set_recording(true);
    has_profile
}

/// See `Recording::parse` in `src/inspect/performance.rs`, which reads this.
#[derive(Serialize)]
struct Written<'a> {
    #[serde(rename = "startedAt")]
    started_at: u64,
    length: u32,
    lost: u32,
    texts: &'a [String],
    /// Kind, name, detail, start and length of each, one after the other. What ended first is first.
    entries: Vec<u32>,
    profile: Option<WrittenProfile<'a>>,
}

#[derive(Serialize)]
struct WrittenProfile<'a> {
    /// Name, address, script, line and column.
    functions: Vec<(&'a str, &'a str, u32, u32, u32)>,
    /// Function and parent of each.
    nodes: Vec<u32>,
    /// Time, length, node and line of each.
    samples: Vec<u32>,
}

fn stop() -> Option<String> {
    slow_steps::set_recording(false);
    let profile = sampling::stop();
    let recording = RECORDING.take()?;
    let profile = profile.filter(|_| recording.has_profile);
    let written = Written {
        started_at: recording.started_at,
        length: micros(recording.started.elapsed()),
        lost: recording.lost,
        texts: &recording.texts.all,
        entries: (recording.entries.iter())
            .flat_map(|it| [it.kind as u32, it.name, it.detail, it.start, it.length])
            .collect(),
        profile: profile.as_ref().map(|profile| WrittenProfile {
            functions: (profile.functions.iter())
                .map(|it| (&*it.name, &*it.file, it.script, it.line, it.column))
                .collect(),
            nodes: (profile.nodes.iter())
                .flat_map(|it| [it.function, it.parent])
                .collect(),
            samples: (profile.samples.iter())
                .flat_map(|it| [it.at, it.length, it.node, it.line])
                .collect(),
        }),
    };
    serde_json::to_string(&written).ok()
}

/// `__sanderlingRecord(what)`, only for the scripts in the inspector's world:
///
/// - `"start"`: records this thread from now on, with a profile of its scripts. Returns "" if there
///   can be no profile, and undefined if somebody records already.
/// - `"profile"`: the same, for `"stopProfile"`.
/// - `"stop"`, `"stopProfile"`: ends it, and returns the recording as JSON. Undefined if there is
///   none of the kind.
/// - `"cancel"`: ends it, and nobody wants it.
/// - `"memory"`: how many bytes the scripts of the thread use.
pub(crate) const RECORD_FUNCTION: &std::ffi::CStr = c"__sanderlingRecord";

/// See [`RECORD_FUNCTION`].
#[expect(unsafe_code)]
pub(crate) unsafe extern "C" fn record(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let what = crate::dom::userscripts::text_argument(&mut realm, &args, 0);
    let is_for_profiler = matches!(what.as_str(), "profile" | "stopProfile");
    let is_recorded = slow_steps::is_recording();
    let answer = match what.as_str() {
        "start" | "profile" if !is_recorded => {
            IS_FOR_PROFILER.set(is_for_profiler);
            Some(if start(true) { "profile" } else { "" }.to_owned())
        },
        "stop" | "stopProfile" if IS_FOR_PROFILER.get() == is_for_profiler => stop(),
        "cancel" => {
            stop();
            None
        },
        "memory" => {
            let used = unsafe { JS_GetGCParameter(&realm, JSGCParamKey::JSGC_BYTES) };
            Some(used.to_string())
        },
        _ => None,
    };
    rooted!(&in(&mut realm) let mut value = UndefinedValue());
    if let Some(answer) = answer {
        answer.to_jsval(&mut realm, value.handle_mut());
    }
    args.rval().set(value.get());
    true
}
