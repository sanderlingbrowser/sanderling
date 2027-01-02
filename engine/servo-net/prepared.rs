/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the page behind a link, loaded whole in a webview nobody sees, before the
//! link is clicked. Most of the time the guess is right, but nobody has asked for the page yet. So
//! until it is opened:
//!
//! - its requests say so (`Sec-Purpose: prefetch;prerender`),
//! - the cookies it gets or sets are its own, and are thrown away with it,
//! - what could change something on a server waits: everything but GET and HEAD, and workers, which
//!   have ways of their own,
//! - nothing it loads goes into the cache,
//! - a page that turns out to be something else than a plain page is given up.
//!
//! There is never more than one. Those that were given up are remembered, as a last request or cookie
//! of theirs can come later than that.

use std::sync::{Arc, LazyLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use headers::{ContentType, HeaderMapExt};
use http::header::CONTENT_DISPOSITION;
use http::{HeaderMap, HeaderValue, Method};
use net_traits::CookieSource;
use net_traits::request::{Destination, Initiator, Request, RequestMode};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use servo_base::id::WebViewId;
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::Notify;

use crate::cookie::ServoCookie;
use crate::cookie_storage::CookieStorage;
use crate::http_loader::HttpState;

/// So many requests may wait for the page to be opened.
const WAITING_LIMIT: usize = 32;

static PAGES: LazyLock<Mutex<FxHashMap<WebViewId, Arc<Prepared>>>> = LazyLock::new(Mutex::default);

/// What is left of those that were given up.
static GONE: LazyLock<Arc<Prepared>> = LazyLock::new(|| {
    let page = Prepared::new(&ServoUrl::parse("about:blank").expect("it is an address"));
    page.give_up();
    Arc::new(page)
});

pub(crate) struct Prepared {
    /// It may only load its own page from here.
    origin: ImmutableOrigin,
    /// A copy of the user's cookies, made at the first use, with the changes of the page.
    jar: RwLock<Option<CookieStorage>>,
    /// The changes, for the user's cookies when the page is opened. Empty from then on.
    changes: Mutex<Vec<(ServoUrl, ServoCookie, CookieSource)>>,
    /// The user's cookies for the site when the copy was made.
    copied: Mutex<Option<Vec<String>>>,
    url: ServoUrl,
    is_broken: AtomicBool,
    is_over: AtomicBool,
    waiting: AtomicUsize,
    over: Notify,
}

/// Call this before the webview loads the address.
pub fn begin(webview: WebViewId, url: &ServoUrl) {
    let page = Prepared::new(url);
    let mut pages = PAGES.lock();
    for before in pages.values_mut() {
        before.give_up();
        *before = GONE.clone();
    }
    pages.insert(webview, Arc::new(page));
}

/// Whether the page may still be opened. If not, load it in the ordinary way.
pub fn is_sound(webview: WebViewId) -> bool {
    of(Some(webview)).is_some_and(|page| !page.is_broken.load(Ordering::Acquire) && page.are_cookies_current())
}

/// Whether the page at this address is being prepared, so that nobody else has to fetch it early.
pub(crate) fn is_coming(url: &ServoUrl) -> bool {
    PAGES.lock().values().any(|page| {
        page.url == *url &&
            !page.is_over.load(Ordering::Acquire) &&
            !page.is_broken.load(Ordering::Acquire)
    })
}

/// The user has opened the page: what it held back happens now.
pub fn open(webview: WebViewId) {
    let mut pages = PAGES.lock();
    if let Some(page) = pages.remove(&webview) {
        // Still under the lock, so that no request sees cookies without these changes.
        if let Some(state) = crate::cookie_access::state() {
            let mut jar = state.cookie_jar.write();
            for (url, cookie, source) in page.changes.lock().drain(..) {
                jar.push(cookie, &url, source);
            }
        }
        page.end();
    }
}

/// The webview closes. Nothing of the page is left.
pub fn give_up(webview: WebViewId) {
    if let Some(page) = PAGES.lock().get_mut(&webview) {
        page.give_up();
        // One for all of them is enough to know them by.
        *page = GONE.clone();
    }
}

pub(crate) fn of(webview: Option<WebViewId>) -> Option<Arc<Prepared>> {
    PAGES.lock().get(&webview?).cloned()
}

impl Prepared {
    fn new(url: &ServoUrl) -> Self {
        Prepared {
            origin: url.origin(),
            jar: RwLock::new(None),
            changes: Mutex::default(),
            copied: Mutex::default(),
            url: url.clone(),
            is_broken: AtomicBool::new(false),
            is_over: AtomicBool::new(false),
            waiting: AtomicUsize::new(0),
            over: Notify::new(),
        }
    }

    fn give_up(&self) {
        self.is_broken.store(true, Ordering::Release);
        self.end();
        self.jar.write().take();
        self.changes.lock().clear();
    }

    fn end(&self) {
        self.is_over.store(true, Ordering::Release);
        self.over.notify_waiters();
    }

    fn are_cookies_current(&self) -> bool {
        let Some(state) = crate::cookie_access::state() else {
            return true;
        };
        let copied = self.copied.lock();
        copied
            .as_ref()
            .is_none_or(|copied| *copied == state.cookie_jar.read().of_site(&self.url))
    }

    /// Runs this with the cookies of the page.
    pub(crate) fn with_cookies<R>(
        &self,
        state: &HttpState,
        read: impl FnOnce(&mut CookieStorage) -> R,
    ) -> R {
        let mut jar = self.jar.write();
        if self.is_over.load(Ordering::Acquire) && self.is_broken.load(Ordering::Acquire) {
            // Nobody will see what this is for.
            return read(&mut CookieStorage::new(0));
        }
        let jar = jar.get_or_insert_with(|| {
            let real = state.cookie_jar.read();
            *self.copied.lock() = Some(real.of_site(&self.url));
            real.unwatched_copy()
        });
        read(jar)
    }

    pub(crate) fn set_cookie(
        &self,
        state: &HttpState,
        cookie: ServoCookie,
        url: &ServoUrl,
        source: CookieSource,
    ) {
        if self.is_over.load(Ordering::Acquire) {
            return;
        }
        self.changes
            .lock()
            .push((url.clone(), cookie.clone(), source));
        self.with_cookies(state, |jar| jar.push(cookie, url, source));
    }

    /// Before a request begins. What could change something, or go on by itself, waits here until
    /// the page is opened. Returns whether the request may go on.
    pub(crate) async fn may_begin(&self, request: &Request) -> bool {
        let is_plain = matches!(request.method, Method::GET | Method::HEAD) &&
            !request.keep_alive &&
            // It would save a file.
            request.initiator != Initiator::Download &&
            !matches!(request.mode, RequestMode::WebSocket { .. }) &&
            !matches!(
                request.destination,
                Destination::Worker | Destination::SharedWorker | Destination::ServiceWorker
            );
        if self.is_over.load(Ordering::Acquire) || is_plain {
            return !self.is_broken.load(Ordering::Acquire) || !self.is_over.load(Ordering::Acquire);
        }
        // A script that waits for the answer holds up its whole process, which others use too.
        if request.synchronous || self.waiting.fetch_add(1, Ordering::AcqRel) >= WAITING_LIMIT {
            // The page goes on without an answer that it would have had.
            self.is_broken.store(true, Ordering::Release);
            return false;
        }
        loop {
            let over = self.over.notified();
            tokio::pin!(over);
            // From here on no call is missed.
            over.as_mut().enable();
            if self.is_over.load(Ordering::Acquire) {
                return !self.is_broken.load(Ordering::Acquire);
            }
            over.await;
        }
    }

    /// Before a request goes out. Returns whether it may.
    pub(crate) fn may_send(&self, request: &mut Request) -> bool {
        if request.destination == Destination::Document &&
            request.current_url().origin() != self.origin
        {
            self.is_broken.store(true, Ordering::Release);
            return false;
        }
        request.headers.insert(
            "Sec-Purpose",
            HeaderValue::from_static("prefetch;prerender"),
        );
        true
    }

    /// What came for the page itself. Files, error pages and the like are not shown this way.
    pub(crate) fn look_at(&self, request: &Request, status: u16, headers: &HeaderMap) {
        let is_bad = headers.contains_key("clear-site-data") ||
            request.destination == Destination::Document &&
                !(300..400).contains(&status) &&
                (!(200..300).contains(&status) ||
                    matches!(status, 204 | 205) ||
                    headers.contains_key(CONTENT_DISPOSITION) ||
                    headers
                        .typed_get::<ContentType>()
                        .is_none_or(|kind| !kind.to_string().starts_with("text/html")));
        if is_bad {
            self.is_broken.store(true, Ordering::Release);
        }
    }
}
