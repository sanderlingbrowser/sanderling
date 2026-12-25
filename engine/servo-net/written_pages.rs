/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Pages that the embedder has written itself, such as the copy of a page for printing. A new
//! webview shows one in place of what is at its address. Nothing is asked for at the address, and no
//! script in the page runs.

use std::collections::HashMap;

use http::header::{CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue};
use net_traits::ResourceFetchTiming;
use net_traits::request::{Destination, Request};
use net_traits::response::{Response, ResponseBody};
use parking_lot::Mutex;
use servo_base::id::WebViewId;

/// The HTML of those that have not been asked for yet.
static PAGES: Mutex<Option<HashMap<WebViewId, String>>> = Mutex::new(None);

/// Call this before the webview loads its address.
pub fn set(webview: WebViewId, html: String) {
    PAGES.lock().get_or_insert_default().insert(webview, html);
}

/// For a webview that closes, which may never have asked.
pub fn forget(webview: WebViewId) {
    if let Some(pages) = &mut *PAGES.lock() {
        pages.remove(&webview);
    }
}

pub(crate) fn answer(request: &Request, timing: ResourceFetchTiming) -> Option<Response> {
    if request.destination != Destination::Document {
        return None;
    }
    let html = PAGES.lock().as_mut()?.remove(&request.target_webview_id?)?;
    let mut response = Response::new(request.current_url(), timing);
    *response.body.lock() = ResponseBody::Done(html.into_bytes());
    let mut set = |name, value| response.headers.insert(name, HeaderValue::from_static(value));
    set(CONTENT_TYPE, "text/html; charset=utf-8");
    set(CONTENT_SECURITY_POLICY, "script-src 'none'");
    Some(response)
}
