/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the answer to the last `document.cookie`, for the rest of the task.
//!
//! Scripts read it many times in a row, and look for one cookie each time. Each question goes to
//! another process and back. The answer is forgotten when a task starts, and when the page sets a
//! cookie or waits for a response, so a page can't see that it was kept.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use net_traits::cookie_context::FramePlace;
use servo_base::id::WebViewId;
use servo_url::ServoUrl;

/// Sanderling: upper bound on cookie cache freshness across tasks (HTTP `Set-Cookie` responses,
/// navigation/constellation messages, and local `document.cookie` / `CookieStore` writes
/// invalidate immediately).
const LONGEST: Duration = Duration::from_millis(250);

struct Known {
    webview_id: WebViewId,
    url: ServoUrl,
    /// The same address gets fewer cookies in a frame of another site.
    place: FramePlace,
    cookies: String,
    since: Instant,
}

thread_local! {
    static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) };
}

pub(crate) fn get(webview_id: WebViewId, url: &ServoUrl, place: &FramePlace) -> Option<String> {
    KNOWN.with_borrow(|known| {
        known
            .as_ref()
            .filter(|known| {
                known.webview_id == webview_id
                    && known.url == *url
                    && known.place == *place
                    && known.since.elapsed() < LONGEST
            })
            .map(|known| known.cookies.clone())
    })
}

pub(crate) fn keep(webview_id: WebViewId, url: ServoUrl, place: FramePlace, cookies: String) {
    KNOWN.set(Some(Known {
        webview_id,
        url,
        place,
        cookies,
        since: Instant::now(),
    }));
}

pub(crate) fn forget() {
    KNOWN.set(None);
}
