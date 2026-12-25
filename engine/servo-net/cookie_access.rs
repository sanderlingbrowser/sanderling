/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: lets the embedder use the cookies of normal windows, for `chrome.cookies`. This goes
//! straight to where they are kept, from any thread. Private windows have others, which nobody
//! gets to see here.

use std::sync::{Arc, PoisonError, RwLock, Weak};

use cookie::Cookie;
use net_traits::CookieSource;
use servo_url::ServoUrl;

use crate::cookie::ServoCookie;
use crate::http_loader::HttpState;

/// A cookie with its domain, its path and, if it has one, its end.
#[derive(Clone, Debug)]
pub struct StoredCookie {
    pub cookie: Cookie<'static>,
    /// Whether only the domain itself gets it, and not those below it.
    pub host_only: bool,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub cookie: StoredCookie,
    pub is_removed: bool,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    /// Somebody set or removed it.
    Explicit,
    /// Another took its place.
    Overwrite,
    /// It took the place of another, and its end has already passed.
    ExpiredOverwrite,
    Expired,
    /// There were too many.
    Evicted,
}

pub type Watcher = Arc<dyn Fn(Change) + Send + Sync>;

static STATE: RwLock<Weak<HttpState>> = RwLock::new(Weak::new());
static WATCHER: RwLock<Option<Watcher>> = RwLock::new(None);

/// It is called on any thread, while the cookies are locked: it must not use them, or wait.
pub fn set_watcher(watcher: Option<Watcher>) {
    *WATCHER.write().unwrap_or_else(PoisonError::into_inner) = watcher;
}

pub(crate) fn use_state(state: &Arc<HttpState>) {
    *STATE.write().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(state);
}

pub(crate) fn tell(cookie: &ServoCookie, is_removed: bool, cause: Cause) {
    let watcher = WATCHER.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(watcher) = &*watcher {
        watcher(Change {
            cookie: cookie.into(),
            is_removed,
            cause,
        });
    }
}

/// Those that `wants` lets through. The ones for longer paths come first, and then older ones.
pub fn cookies(wants: impl Fn(&StoredCookie) -> bool) -> Vec<StoredCookie> {
    let Some(state) = state() else {
        return Vec::new();
    };
    let mut jar = state.cookie_jar.write();
    jar.remove_all_expired_cookies();
    jar.all_sorted()
        .into_iter()
        .map(StoredCookie::from)
        .filter(wants)
        .collect()
}

/// The cookies that a request to this address would have.
pub fn cookies_for(url: &ServoUrl) -> Vec<StoredCookie> {
    let Some(state) = state() else {
        return Vec::new();
    };
    let mut jar = state.cookie_jar.write();
    jar.remove_expired_cookies_for_url(url);
    jar.stored_for_url(url)
        .into_iter()
        .map(StoredCookie::from)
        .collect()
}

/// As if a response from this address had set it. False if that is not allowed.
pub fn set(url: &ServoUrl, cookie: Cookie<'static>) -> bool {
    let Some(state) = state() else {
        return false;
    };
    let Some(cookie) = ServoCookie::new_wrapped(cookie, url, CookieSource::HTTP) else {
        return false;
    };
    state
        .cookie_jar
        .write()
        .push(cookie, url, CookieSource::HTTP);
    true
}

/// Removes the cookies with this name that a request to the address would have. Returns whether
/// there were any.
pub fn remove(url: &ServoUrl, name: &str) -> bool {
    state().is_some_and(|state| state.cookie_jar.write().remove_for_url(url, name))
}

fn state() -> Option<Arc<HttpState>> {
    STATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade()
}

impl From<&ServoCookie> for StoredCookie {
    fn from(cookie: &ServoCookie) -> Self {
        Self {
            cookie: cookie.cookie.clone(),
            host_only: cookie.host_only,
        }
    }
}
