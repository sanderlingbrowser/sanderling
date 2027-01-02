/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: hands the machine code of a site's scripts on to the next process that has pages of
//! it, by way of the browser (`code_store.rs` in the constellation).

use std::io::Write;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use http::header::{self, HeaderMap};
use js::{
    LastingMachineCode, give_machine_code, never_keep_machine_code, report_machine_code,
    take_machine_code_later,
};
use servo_base::generic_channel::{self, GenericSharedMemory};
use servo_base::id::{PipelineId, WebViewId};
use servo_config::opts;
use servo_constellation_traits::{
    NewMachineCode, ScriptToConstellationMessage, ScriptToConstellationSender, StoredMachineCode,
};
use servo_url::ServoUrl;

/// How much the browser takes.
const MOST: usize = 16 << 20;

/// To be called for each page before it loads. The first one asks the browser what there is, so that
/// the answer is there when the first script comes.
pub(crate) fn ask(
    browser: &ScriptToConstellationSender,
    webview: WebViewId,
    page: PipelineId,
    url: &ServoUrl,
) {
    static ASKED: Once = Once::new();
    if !opts::get().multiprocess || !matches!(url.scheme(), "http" | "https") {
        return;
    }
    ASKED.call_once(|| {
        let Some((sender, receiver)) = generic_channel::channel::<StoredMachineCode>() else {
            return;
        };
        let question = ScriptToConstellationMessage::GetMachineCode(sender);
        if browser.send((webview, page, question)).is_err() {
            return;
        }
        // SAFETY: the browser gives only what a process of the same program gave for this site, and
        // nobody else has this copy.
        unsafe {
            take_machine_code_later(Box::new(move || {
                let answer = receiver.recv().unwrap_or_default();
                COUNTS.store(answer.counts, Ordering::Relaxed);
                let lasting = LastingMachineCode {
                    is_on: answer.lasts,
                    is_choosy: answer.is_choosy,
                    scheme: "https://",
                };
                (answer.code.map(|code| Box::new(Code(code)) as _), lasting)
            }))
        };
    });
}

/// Gives what is new to the browser. The pages that ran the scripts have to be there still.
pub(crate) fn store(browser: &ScriptToConstellationSender, webview: WebViewId, page: PipelineId) {
    if !opts::get().multiprocess {
        return;
    }
    if let Some(gift) = give_machine_code(MOST) {
        let code = NewMachineCode {
            all: GenericSharedMemory::from_vec(gift.all),
            lasting: gift.lasting.map(GenericSharedMemory::from_vec),
            cost: gift.cost.as_micros().try_into().unwrap_or(u64::MAX),
        };
        let message = ScriptToConstellationMessage::StoreMachineCode(code);
        _ = browser.send((webview, page, message));
    }
    if COUNTS.load(Ordering::Relaxed) {
        // The error output of a page process goes where the user of the measurements said. Other
        // processes write there too, so this has to be a single write.
        let line = format!(
            "machine code counts: {{\"pid\":{},\"counts\":{}}}\n",
            std::process::id(),
            report_machine_code()
        );
        _ = std::io::stderr().write_all(line.as_bytes());
    }
}

/// To be called with the headers of the answer that a script came with. If the site wants no copies
/// of it, nothing that is made of it is kept either.
pub(crate) fn note_headers(url: &ServoUrl, headers: Option<&HeaderMap>) {
    // Files of extensions come without any.
    let is_unwanted = headers.map_or(url.scheme() != "chrome-extension", |headers| {
        headers
            .get_all(header::CACHE_CONTROL)
            .iter()
            .any(|value| {
                value.as_bytes().split(|&b| b == b',').any(|part| {
                    part.trim_ascii().eq_ignore_ascii_case(b"no-store")
                })
            })
    });
    if is_unwanted {
        never_keep_machine_code(url.as_str());
    }
}

static COUNTS: AtomicBool = AtomicBool::new(false);

struct Code(GenericSharedMemory);

impl AsRef<[u8]> for Code {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
