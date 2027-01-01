//! Blocks ads and trackers with public filter lists, for all pages and without an extension.
//!
//! Requests are checked where they are made, on the network's threads (`filters.rs`). What is left
//! of ads on the page is hidden by the engine (`hiding.rs`). The lists come with the program, and
//! newer ones are fetched now and then (`lists.rs`).

mod filters;
mod hiding;
pub mod lists;
mod page_script;
mod sorted;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};

use net_traits::pub_domains::reg_suffix;
use net_traits::request::{Destination, Origin, Request};
use rustc_hash::FxHashSet;
use servo::page_filter::{Content, Hiding, PageFilter};
use servo::{EventLoopWaker, WebViewId};
use url::Url;

pub use self::filters::Answer;
use self::filters::Filters;
use self::hiding::PageHiding;
use crate::extensions::SCHEME;
use crate::extensions::rules::{Facts, hash};

/// Some pages ask for a new address again and again.
const MOST_COUNTED: usize = 9_999;

#[derive(Default)]
pub struct AdBlocker {
    /// Sanderling: atomic mirror of the user's on/off choice so hot-path checks take no lock.
    is_on: AtomicBool,
    choices: RwLock<Choices>,
    /// Sanderling: shared read lock for steady-state filter lookups so concurrent network threads
    /// never serialize on a Mutex once startup loading finishes.
    filters: RwLock<Option<Arc<Filters>>>,
    /// Sanderling: mirrors `loading` so `filters()` skips the Mutex/Condvar after startup.
    is_loading: AtomicBool,
    loading: Mutex<bool>,
    /// Requests wait for this, so that the first page is filtered too.
    has_loaded: Condvar,
    pages: Mutex<HashMap<WebViewId, Page>>,
    /// Whether a count may have changed since this was last asked.
    has_blocked: AtomicBool,
    waker: Mutex<Option<Box<dyn EventLoopWaker>>>,
}

/// What the user has chosen.
#[derive(Default)]
struct Choices {
    /// See [`site`].
    allowed_sites: HashSet<String>,
}

/// What is known about a tab's page.
#[derive(Default)]
struct Page {
    url: Option<Url>,
    /// Whether nothing is blocked or hidden here. None until it matters, because the lists may not
    /// have been read when the first page is asked for, and it should not wait for them.
    is_allowed: Option<bool>,
    /// The hashes of the addresses that were blocked. The first look at a page asks for a file, and
    /// then the page does again, which counts once.
    blocked: FxHashSet<u64>,
}

/// What a site is called in the user's choices: `example.com` for `www.example.com`.
pub fn site(url: &Url) -> Option<String> {
    let host = url
        .host_str()
        .filter(|_| matches!(url.scheme(), "http" | "https"))?;
    let site = reg_suffix(host);
    Some(if site.is_empty() { host } else { site }.to_owned())
}

impl AdBlocker {
    /// Changes what the user has chosen. Pages that are open stay as they are.
    pub fn choose(&self, is_on: bool, allowed_sites: impl IntoIterator<Item = String>) {
        self.is_on.store(is_on, Ordering::Release);
        *write(&self.choices) = Choices {
            allowed_sites: allowed_sites.into_iter().collect(),
        };
        if !is_on {
            let _guard = lock(&self.loading);
            self.has_loaded.notify_all();
        }
    }

    /// How to have the button drawn again.
    pub fn set_waker(&self, waker: Box<dyn EventLoopWaker>) {
        *lock(&self.waker) = Some(waker);
    }

    pub fn is_on(&self) -> bool {
        self.is_on.load(Ordering::Acquire)
    }

    /// Whether the user lets this page have ads.
    pub fn is_allowed_by_user(&self, url: &Url) -> bool {
        site(url).is_some_and(|site| read(&self.choices).allowed_sites.contains(&site))
    }

    /// How many requests of a tab's page were blocked.
    pub fn blocked(&self, webview: WebViewId) -> usize {
        lock(&self.pages)
            .get(&webview)
            .map_or(0, |page| page.blocked.len())
    }

    /// Whether `blocked` may have changed since this was last called.
    pub fn take_has_blocked(&self) -> bool {
        self.has_blocked.swap(false, Ordering::Relaxed)
    }

    pub fn page_closed(&self, webview: WebViewId) {
        lock(&self.pages).remove(&webview);
    }

    fn has_filters(&self) -> bool {
        read(&self.filters).is_some()
    }

    /// Requests wait from here until there are filters, or [`AdBlocker::set_filters`] says that
    /// there are none.
    fn begin_loading(&self) {
        *lock(&self.loading) = true;
        self.is_loading.store(true, Ordering::Release);
    }

    fn set_shared_filters(&self, filters: Option<Arc<Filters>>) {
        *write(&self.filters) = filters;
        let mut loading = lock(&self.loading);
        *loading = false;
        self.is_loading.store(false, Ordering::Release);
        self.has_loaded.notify_all();
    }

    fn set_filters(&self, filters: Option<Filters>) {
        self.set_shared_filters(filters.map(Arc::new));
    }

    fn filters(&self) -> Option<Arc<Filters>> {
        // Sanderling: fast path once lists have loaded takes only a shared RwLock read.
        if !self.is_loading.load(Ordering::Acquire) {
            return read(&self.filters).clone();
        }
        // Sanderling: if called on a multi-threaded Tokio worker during startup, wrap the
        // Condvar wait in `block_in_place` so other async tasks can keep progressing.
        let wait = || {
            let mut loading = lock(&self.loading);
            while *loading && self.is_on() {
                loading = self
                    .has_loaded
                    .wait(loading)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        }) {
            tokio::task::block_in_place(wait);
        } else {
            wait();
        }
        read(&self.filters).clone()
    }

    /// What to do with a request. Called on the network's threads.
    pub fn check(&self, request: &Request) -> Answer {
        self.check_with_facts(request, None)
    }

    /// Sanderling: reuses pre-built [`Facts`] when extension rules already computed them for this
    /// request, avoiding a duplicate URL clone/lowercase/token-hash pass.
    pub(crate) fn check_with_facts(&self, request: &Request, facts: Option<&Facts>) -> Answer {
        let url = request.current_url();
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return Answer::Pass;
        }
        // An extension's own requests are its own business.
        if let Origin::Origin(origin) = &request.origin
            && origin.scheme() == Some(SCHEME)
        {
            return Answer::Pass;
        }
        let webview = request.target_webview_id;
        if request.destination == Destination::Document {
            if let Some(webview) = webview {
                self.page_opened(webview, url.as_url());
            }
            return Answer::Pass;
        }
        if !self.is_on() || webview.is_some_and(|webview| self.is_allowed(webview)) {
            return Answer::Pass;
        }
        let Some(filters) = self.filters() else {
            return Answer::Pass;
        };
        let answer = match facts {
            Some(facts) => filters.check(facts),
            None => filters.check(&Facts::new(request, url.as_url(), 0)),
        };
        if answer != Answer::Pass {
            self.count(webview, url.as_url());
        }
        answer
    }

    /// Whether the lists name a window that a page opens as advertising. Called where the window is
    /// drawn, so this does not wait for lists that are still being read.
    pub fn blocks_window(&self, opener: &Url, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https")
            || !self.is_on()
            || self.is_allowed_by_user(opener)
        {
            return false;
        }
        let filters = read(&self.filters).clone();
        filters.is_some_and(|filters| {
            filters.blocks_window(&Facts::of_frame(url, opener))
                && !filters.is_allowed_page(&Facts::of_page(opener))
        })
    }

    fn page_opened(&self, webview: WebViewId, url: &Url) {
        let page = Page {
            url: Some(url.clone()),
            // As the user has chosen now, not later.
            is_allowed: self.is_allowed_by_user(url).then_some(true),
            blocked: FxHashSet::default(),
        };
        lock(&self.pages).insert(webview, page);
        self.has_blocked.store(true, Ordering::Relaxed);
    }

    fn is_allowed(&self, webview: WebViewId) -> bool {
        let url = match lock(&self.pages).get(&webview) {
            Some(Page {
                is_allowed: None,
                url: Some(url),
                ..
            }) => url.clone(),
            page => return page.and_then(|page| page.is_allowed).unwrap_or_default(),
        };
        let filters = self.filters();
        let is_allowed =
            filters.is_some_and(|filters| filters.is_allowed_page(&Facts::of_page(&url)));
        if let Some(page) = lock(&self.pages).get_mut(&webview)
            && page.url.as_ref() == Some(&url)
        {
            page.is_allowed.get_or_insert(is_allowed);
        }
        is_allowed
    }

    fn count(&self, webview: Option<WebViewId>, url: &Url) {
        let Some(webview) = webview else { return };
        {
            let mut pages = lock(&self.pages);
            let blocked = &mut pages.entry(webview).or_default().blocked;
            if blocked.len() >= MOST_COUNTED || !blocked.insert(hash(url.as_str())) {
                return;
            }
        }
        if !self.has_blocked.swap(true, Ordering::Relaxed)
            && let Some(waker) = &*lock(&self.waker)
        {
            waker.wake();
        }
    }
}

impl PageFilter for AdBlocker {
    fn hiding_for(
        &self,
        webview: WebViewId,
        url: &Url,
        is_top_level: bool,
    ) -> Option<Arc<dyn Hiding>> {
        let host = url
            .host_str()
            .filter(|_| matches!(url.scheme(), "http" | "https"))?;
        if !self.is_on() {
            return None;
        }
        // A page can also come back without a request.
        let is_known = |page: &Page| {
            let old = page.url.as_ref();
            old.is_some_and(|old| old.host_str() == url.host_str())
        };
        if is_top_level && !lock(&self.pages).get(&webview).is_some_and(is_known) {
            self.page_opened(webview, url);
        }
        if self.is_allowed(webview) {
            return None;
        }
        let filters = self.filters()?;
        let page = Facts::of_page(url);
        let (hides, is_generic) = filters.hides(&page);
        if !hides || filters.is_allowed_page(&page) {
            return None;
        }
        Some(Arc::new(PageHiding::new(filters, host, is_generic)))
    }

    fn blocks(&self, webview: WebViewId, page: &Url, url: &Url, content: Content) -> bool {
        if !self.is_on() || self.is_allowed(webview) {
            return false;
        }
        let facts = match content {
            Content::Frame => Facts::of_frame(url, page),
            Content::Image => Facts::of_image(url, page),
        };
        let is_blocked = self
            .filters()
            .is_some_and(|filters| filters.check(&facts) != Answer::Pass);
        // The request for an image has been counted already.
        if is_blocked && content == Content::Frame {
            self.count(Some(webview), url);
        }
        is_blocked
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the lists that come with the program.
    #[test]
    fn real_lists() {
        let lists = [
            include_str!("../../lists/easylist.txt"),
            include_str!("../../lists/easyprivacy.txt"),
        ];
        let started = std::time::Instant::now();
        let filters = Filters::read(&lists);
        println!("read in {:?}, {}", started.elapsed(), filters.describe());
        let check = |url: &str, page: &str| {
            let (url, page) = (Url::parse(url).unwrap(), Url::parse(page).unwrap());
            filters.check(&Facts::of_frame(&url, &page))
        };
        let news = "https://www.example-news.com/";
        for url in [
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "https://tpc.googlesyndication.com/safeframe/1-0-40/html/container.html",
            "https://www.google-analytics.com/analytics.js",
            "https://ib.adnxs.com/ut/v3/prebid",
            "https://cdn.taboola.com/libtrc/x/loader.js",
        ] {
            assert_eq!(check(url, news), Answer::Block, "{url}");
        }
        let fine = [
            "https://www.example-news.com/story/2026/12/24/index.html",
            "https://www.youtube.com/embed/abc",
            "https://cdn.example-news.com/static/app.3f9a1.js?v=2",
            "https://fonts.gstatic.com/s/inter/v13/a.woff2",
        ];
        for url in fine {
            assert_eq!(check(url, news), Answer::Pass, "{url}");
        }
        // Ordinary requests to where windows must not go.
        assert_eq!(check("https://123vidz.com/", news), Answer::Pass);
        let started = std::time::Instant::now();
        let rounds = 20_000;
        for _ in 0..rounds {
            for url in fine {
                std::hint::black_box(check(url, news));
            }
        }
        let each = started.elapsed() / (rounds * fine.len() as u32);
        println!("a request takes {each:?}");

        // A page that has nothing to hide gets no stylesheet, which would cost it time.
        let hiding = hiding::PageHiding::new(Arc::new(filters), "www.example-news.com", true);
        servo::page_filter::Hiding::selectors(&hiding, &mut |selector| {
            panic!("every page gets {selector}");
        });
    }

    #[test]
    fn real_windows() {
        let blocker = AdBlocker::default();
        blocker.choose(true, ["friend.com".to_owned()]);
        let blocks = |url: &str, opener: &str| {
            blocker.blocks_window(&Url::parse(opener).unwrap(), &Url::parse(url).unwrap())
        };
        let shop = "https://shop.example/";
        let ad = "https://www.123vidz.com/x";
        // This would hang if it waited for the lists.
        blocker.begin_loading();
        assert!(!blocks(ad, shop));
        blocker.set_filters(Some(Filters::read(&[
            include_str!("../../lists/easylist.txt"),
            include_str!("../../lists/easyprivacy.txt"),
            "@@||fine.com^$document",
        ])));
        for url in [
            ad,
            "https://html-load.com/",
            "https://any.net/popunder.php",
            "https://any.net/afu.php?zoneid=1",
            "https://104.1.2.3/",
        ] {
            assert!(blocks(url, shop), "{url}");
        }
        assert!(blocks("https://bit.ly/x", "https://www.ouo.io/"));
        // A page without an address of its own.
        assert!(blocks(ad, "about:blank"));
        for url in [
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=1&redirect_uri=https%3A%2F%2Fshop.example%2F",
            "https://appleid.apple.com/auth/authorize?client_id=example&response_mode=web_message",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=1",
            "https://github.com/login/oauth/authorize?client_id=1",
            "https://www.facebook.com/v19.0/dialog/oauth?client_id=1&display=popup",
            "https://www.paypal.com/checkoutnow?token=1",
            "https://bit.ly/x",
            "https://ads.google.com/home/",
            // Only for requests.
            "https://ib.adnxs.com/",
            "about:blank",
            "data:text/html,x",
        ] {
            assert!(!blocks(url, shop), "{url}");
        }
        assert!(!blocks(ad, "https://www.friend.com/"));
        assert!(!blocks(ad, "https://www.fine.com/"));
        blocker.choose(false, []);
        assert!(!blocks(ad, shop));
        blocker.choose(true, []);
        blocker.set_filters(None);
        assert!(!blocks(ad, shop));
    }
}
