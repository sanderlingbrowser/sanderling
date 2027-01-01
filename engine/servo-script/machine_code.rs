/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: hands the machine code of a site's or extension's scripts on to the next process
//! that has pages of it, by way of the browser (`code_store.rs` in the constellation).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use js::{give_machine_code, take_machine_code_later};
use servo_base::generic_channel::{self, GenericSharedMemory};
use servo_base::id::{PipelineId, WebViewId};
use servo_config::opts;
use servo_constellation_traits::{ScriptToConstellationMessage, ScriptToConstellationSender};
use servo_url::ServoUrl;
use servo_url::origin::EXTENSION_SCHEME;

/// How much the browser takes.
// Sanderling: raised from 32 MiB to 64 MiB to match `code_store::MOST_FOR_A_SITE` and `Kept::MOST_FOR_NOW`.
const MOST: usize = 64 << 20;

/// Minimum interval before the background flusher sends another update if `store()` just ran.
const MIN_BACKGROUND_GAP: Duration = Duration::from_secs(1);

static LAST_STORED: Mutex<Option<Instant>> = Mutex::new(None);

type WakeState = Option<(ScriptToConstellationSender, WebViewId, PipelineId, bool)>;

/// Sanderling: wake channel for the background `MachineCodeStore` thread so `ScriptThread`
/// can request an async flush via [`request_store_async`] without blocking.
static WAKE: (Mutex<WakeState>, Condvar) = (Mutex::new(None), Condvar::new());

/// Sanderling: set once `MachineCodeStore` has spawned so early `request_store_async` calls
/// cannot pre-arm `WAKE` before `ask()` runs.
static THREAD_STARTED: AtomicBool = AtomicBool::new(false);

/// To be called for each page before it loads. The first one asks the browser what there is, so that
/// the answer is there when the first script comes.
pub(crate) fn ask(
    browser: &ScriptToConstellationSender,
    webview: WebViewId,
    page: PipelineId,
    url: &ServoUrl,
) {
    static ASKED: Once = Once::new();
    // Sanderling: enable IPC machine-code caching for both web origins and sandboxed extension
    // processes (`chrome-extension://`).
    if !opts::get().multiprocess
        || !matches!(url.scheme(), "http" | "https" | EXTENSION_SCHEME)
    {
        return;
    }
    ASKED.call_once(|| {
        let Some((sender, receiver)) = generic_channel::channel::<Option<GenericSharedMemory>>()
        else {
            return;
        };
        let question = ScriptToConstellationMessage::GetMachineCode(sender);
        if browser.send((webview, page, question)).is_err() {
            return;
        }
        // SAFETY: the browser gives only what a process of the same program gave for this site or
        // extension, and nobody else has this copy.
        unsafe {
            take_machine_code_later(Box::new(move || {
                let code = receiver.recv().ok()??;
                Some(Box::new(Code(code)))
            }))
        };
        // Sanderling: defer initial background flush from 2.5s to 10s so it never fires mid-load
        // on heavy SPAs like Gmail, while waking immediately on `request_store_async(...)`.
        let browser = browser.clone();
        if std::thread::Builder::new()
            .name("MachineCodeStore".to_owned())
            .spawn(move || {
                let mut delays = [Duration::from_millis(10_000), Duration::from_secs(15)]
                    .into_iter();
                let mut current = (browser, webview, page);
                loop {
                    let wait = delays.next().unwrap_or(Duration::from_secs(30));
                    let woke = {
                        let (lock, cv) = &WAKE;
                        let guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                        let (mut guard, _) = cv
                            .wait_timeout_while(guard, wait, |slot| {
                                slot.as_ref().is_none_or(|(_, _, _, pending)| !*pending)
                            })
                            .unwrap_or_else(|err| err.into_inner());
                        if let Some((b, wv, p, pending)) = guard.as_mut()
                            && *pending
                        {
                            *pending = false;
                            Some((b.clone(), *wv, *p))
                        } else {
                            None
                        }
                    };
                    if let Some(target) = woke {
                        current = target;
                    }
                    if !store_inner(&current.0, current.1, current.2, false) {
                        break;
                    }
                }
            })
            .is_ok()
        {
            THREAD_STARTED.store(true, Ordering::Release);
        }
    });
}

/// Sanderling: wake the background `MachineCodeStore` thread to flush new compiled code
/// without blocking `ScriptThread`.
pub(crate) fn request_store_async(
    browser: &ScriptToConstellationSender,
    webview: WebViewId,
    page: PipelineId,
) {
    if !opts::get().multiprocess || !THREAD_STARTED.load(Ordering::Acquire) {
        return;
    }
    let (lock, cv) = &WAKE;
    let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
    *guard = Some((browser.clone(), webview, page, true));
    cv.notify_one();
}

/// Gives what is new to the browser. The pages that ran the scripts have to be there still.
pub(crate) fn store(browser: &ScriptToConstellationSender, webview: WebViewId, page: PipelineId) {
    _ = store_inner(browser, webview, page, true);
}

fn store_inner(
    browser: &ScriptToConstellationSender,
    webview: WebViewId,
    page: PipelineId,
    force: bool,
) -> bool {
    if !opts::get().multiprocess {
        return false;
    }
    if !force
        && let Ok(last) = LAST_STORED.lock()
        && last.is_some_and(|at| at.elapsed() < MIN_BACKGROUND_GAP)
    {
        return true;
    }
    let Some(code) = give_machine_code(MOST) else {
        return true;
    };
    if let Ok(mut last) = LAST_STORED.lock() {
        *last = Some(Instant::now());
    }
    let code = GenericSharedMemory::from_vec(code);
    let message = ScriptToConstellationMessage::StoreMachineCode(code);
    browser.send((webview, page, message)).is_ok()
}

struct Code(GenericSharedMemory);

impl AsRef<[u8]> for Code {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
