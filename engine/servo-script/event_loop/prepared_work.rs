/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: a page that is prepared before the user has clicked its link may not work for
//! long. It can share its thread with the page that shows, and nobody may ever open it. Above the
//! limit its scripts end, and the page is given up: a click loads it in the ordinary way then.

use std::cell::Cell;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use net_traits::{CoreResourceMsg, CoreResourceThread};
use servo_base::id::WebViewId;

use crate::runtime::script_runtime::ThreadSafeJSContext;

/// More than twice of what the largest news pages need on a slow machine.
const LIMIT: Duration = Duration::from_secs(4);

/// How often a script that is running gets asked whether it may go on.
const BETWEEN_QUESTIONS: Duration = Duration::from_millis(100);

/// Longer than the browser keeps such a page.
const LONGEST: Duration = Duration::from_secs(60);

struct Work {
    webview: WebViewId,
    /// What it took until now, without the task that runs.
    spent: Cell<Duration>,
    started: Cell<Option<Instant>>,
    is_given_up: Cell<bool>,
    network: CoreResourceThread,
    /// Ends the questions when it is dropped.
    _asks: Sender<()>,
}

thread_local! {
    /// There is never more than one such page.
    static WORK: Cell<Option<Box<Work>>> = const { Cell::new(None) };
}

fn with<R>(act: impl FnOnce(&Work) -> R) -> Option<R> {
    WORK.with(|cell| {
        let work = cell.take()?;
        let result = act(&work);
        cell.set(Some(work));
        Some(result)
    })
}

/// A prepared page comes to this thread.
pub(crate) fn begin(webview: WebViewId, network: CoreResourceThread, script: ThreadSafeJSContext) {
    let (asks, is_over) = channel();
    let has_started = thread::Builder::new()
        .name("PreparedPage".to_owned())
        .spawn(move || ask(script, is_over));
    if has_started.is_err() {
        return;
    }
    WORK.set(Some(Box::new(Work {
        webview,
        spent: Cell::default(),
        started: Cell::default(),
        is_given_up: Cell::default(),
        network,
        _asks: asks,
    })));
}

fn ask(script: ThreadSafeJSContext, is_over: Receiver<()>) {
    // A page is never prepared for so long, so this ends even if nobody says so.
    let end = Instant::now() + LONGEST;
    while Instant::now() < end &&
        is_over.recv_timeout(BETWEEN_QUESTIONS) == Err(RecvTimeoutError::Timeout)
    {
        script.request_interrupt_callback();
    }
}

/// The page was opened or is gone.
pub(crate) fn end(webview: WebViewId) {
    if with(|work| work.webview == webview) == Some(true) {
        WORK.set(None);
    }
}

/// Whether there is such a page here at all.
pub(crate) fn webview() -> Option<WebViewId> {
    with(|work| work.webview)
}

/// Counts what happens until this is dropped.
pub(crate) struct Task(());

impl Task {
    /// For a task of the prepared page only. `None` if it is part of another.
    pub(crate) fn new() -> Option<Self> {
        with(|work| {
            let is_new = work.started.get().is_none();
            is_new.then(|| {
                work.started.set(Some(Instant::now()));
                Self(())
            })
        })
        .flatten()
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        may_go_on();
        with(|work| {
            if let Some(started) = work.started.take() {
                work.spent.set(work.spent.get() + started.elapsed());
            }
        });
    }
}

/// Whether the script that runs now may do so.
pub(crate) fn may_go_on() -> bool {
    with(|work| {
        let Some(started) = work.started.get() else {
            // It is a script of another page.
            return true;
        };
        if work.spent.get() + started.elapsed() < LIMIT {
            return true;
        }
        if !work.is_given_up.replace(true) {
            let _ = work
                .network
                .send(CoreResourceMsg::GiveUpPrepared(work.webview));
        }
        false
    })
    .unwrap_or(true)
}
