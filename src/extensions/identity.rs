//! `chrome.identity.launchWebAuthFlow`: signing in at a site that then sends the browser to an
//! address of the extension's, `https://ID.chromiumapp.org/`. Nothing is ever loaded from there. The
//! address goes to the extension, with what the site has put into it, and the page closes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use net::request_filter::set_request_filter;
use serde_json::{Value, json};
use servo::{EventLoopWaker, StringRequest, WebView, WebViewId};
use url::Url;

use super::{Extensions, Installed};

const NOT_APPROVED: &str = "The user did not approve access.";
const NOT_LOADED: &str = "Authorization page could not be loaded.";
const NEEDS_USER: &str = "User interaction required.";
const CLOSING: &str = "The browser is closing.";

/// How long a page that the user does not see may take, at most. The same as in Chrome.
const HIDDEN_LIMIT: Duration = Duration::from_secs(60);

/// The pages where someone signs in, for the network's threads.
#[derive(Default)]
pub struct Returns(Mutex<State>);

#[derive(Default)]
struct State {
    /// The host that each page may come back to.
    hosts: HashMap<WebViewId, String>,
    caught: Vec<(WebViewId, Url)>,
    waker: Option<Arc<dyn EventLoopWaker>>,
}

impl Returns {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_waker(&self, waker: Arc<dyn EventLoopWaker>) {
        self.lock().waker = Some(waker);
    }

    /// Whether this address, which the page is about to open, is its way back.
    pub fn is_return(&self, webview: WebViewId, url: &Url) -> bool {
        self.lock().is_return(webview, url)
    }

    /// The same, and keeps the address for the extension if it is.
    pub fn catch(&self, webview: WebViewId, url: &Url) -> bool {
        let mut state = self.lock();
        let is_return = state.is_return(webview, url);
        if is_return {
            // The first one counts.
            state.hosts.remove(&webview);
            state.caught.push((webview, url.clone()));
            if let Some(waker) = &state.waker {
                waker.wake();
            }
        }
        is_return
    }
}

impl State {
    fn is_return(&self, webview: WebViewId, url: &Url) -> bool {
        let host = self.hosts.get(&webview);
        host.is_some_and(|host| url.scheme() == "https" && url.host_str() == Some(host))
    }
}

/// A page where the user, or a site that knows the user already, says yes or no.
pub(super) struct SignIn {
    extension_id: String,
    webview: WebView,
    /// Whether the user sees it, in a tab.
    is_shown: bool,
    /// Whether it ends when the page has loaded and has not come back.
    ends_on_load: bool,
    until: Option<Instant>,
    request: StringRequest,
}

struct Ended {
    webview: WebView,
    is_shown: bool,
}

impl Extensions {
    /// `chrome.identity.launchWebAuthFlow`.
    pub(super) fn sign_in(&self, installed: &Installed, details: &Value, request: StringRequest) {
        let extension = &installed.extension;
        let url = details["url"].as_str().and_then(|url| Url::parse(url).ok());
        let Some(url) = url.filter(|url| matches!(url.scheme(), "http" | "https")) else {
            return request.failure(NOT_LOADED.into());
        };
        set_request_filter(Some(self.rules.clone()));
        let is_shown = details["interactive"] == true;
        let webview = if is_shown {
            match self.open_tab(url, true) {
                Ok(tab) => tab,
                Err(error) => return request.failure(error),
            }
        } else {
            match self.open_hidden(url) {
                Some(page) => page,
                None => return request.failure(CLOSING.into()),
            }
        };
        let host = format!("{}.chromiumapp.org", extension.id);
        self.rules.returns.lock().hosts.insert(webview.id(), host);
        let limit = details["timeoutMsForNonInteractive"].as_u64();
        let limit = limit.map_or(HIDDEN_LIMIT, |limit| {
            Duration::from_millis(limit).min(HIDDEN_LIMIT)
        });
        self.sign_ins.borrow_mut().push(SignIn {
            extension_id: extension.id.clone(),
            webview,
            is_shown,
            ends_on_load: !is_shown && details["abortOnLoadForNonInteractive"] != false,
            until: (!is_shown).then(|| Instant::now() + limit),
            request,
        });
    }

    /// Gives the addresses that sites have sent the browser back to. Returns when to call this
    /// again.
    pub(super) fn look_at_sign_ins(&self, now: Instant) -> Option<Instant> {
        if self.sign_ins.borrow().is_empty() {
            return None;
        }
        let caught = std::mem::take(&mut self.rules.returns.lock().caught);
        for (webview, url) in caught {
            self.end_sign_ins(|it| it.webview.id() == webview, Ok(&url));
        }
        self.end_sign_ins(|it| it.until.is_some_and(|until| until <= now), Err(NEEDS_USER));
        self.sign_ins.borrow().iter().filter_map(|it| it.until).min()
    }

    /// The page has loaded, and did not lead back to the extension.
    pub(super) fn sign_in_loaded(&self, webview: WebViewId) {
        // It can have come back just now.
        self.look_at_sign_ins(Instant::now());
        let is_done = |it: &SignIn| {
            it.webview.id() == webview
                && it.ends_on_load
                && it.webview.url().is_some_and(|url| url.as_str() != "about:blank")
        };
        self.end_sign_ins(is_done, Err(NEEDS_USER));
    }

    pub(super) fn sign_in_closed(&self, webview: WebViewId) {
        self.look_at_sign_ins(Instant::now());
        self.take_sign_ins(|it| it.webview.id() == webview, Err(NOT_APPROVED));
    }

    pub(super) fn end_sign_ins_of(&self, extension_id: &str) {
        self.end_sign_ins(|it| it.extension_id == extension_id, Err(NOT_APPROVED));
    }

    pub(super) fn end_all_sign_ins(&self) {
        self.take_sign_ins(|_| true, Err(CLOSING));
    }

    fn end_sign_ins(&self, is_over: impl Fn(&SignIn) -> bool, result: Result<&Url, &str>) {
        for sign_in in self.take_sign_ins(is_over, result) {
            let id = sign_in.webview.id();
            if !sign_in.is_shown {
                self.page_closed(id);
            } else if self.is_tab(id)
                && let Some(environment) = self.environment()
                && let Err(error) = environment.tabs.close(id)
            {
                eprintln!("sanderling: could not close a tab: {error}");
            }
        }
    }

    /// Answers them, and leaves their pages open.
    fn take_sign_ins(
        &self,
        is_over: impl Fn(&SignIn) -> bool,
        result: Result<&Url, &str>,
    ) -> Vec<Ended> {
        let over: Vec<_> = {
            let mut sign_ins = self.sign_ins.borrow_mut();
            sign_ins.extract_if(.., |it| is_over(it)).collect()
        };
        let answer = |sign_in: SignIn| {
            let id = sign_in.webview.id();
            self.rules.returns.lock().hosts.remove(&id);
            match result {
                Ok(url) => sign_in.request.success(json!({ "value": url }).to_string()),
                Err(error) => sign_in.request.failure(error.into()),
            }
            Ended {
                webview: sign_in.webview,
                is_shown: sign_in.is_shown,
            }
        };
        over.into_iter().map(answer).collect()
    }
}
