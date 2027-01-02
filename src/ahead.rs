//! Loads Gmail before the user opens it, if they have asked for that in the settings. It takes the
//! engine many seconds, and nothing of that is left to wait for then.
//!
//! The page is no tab: it is in no list, no session and no history until the user opens Gmail, and
//! then becomes their tab. It is let go when memory gets short, when nobody has come for it in a
//! while, and when the user has signed out. There is one in all windows together, and one turn for
//! each start of the browser, so that it cannot go back and forth.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use sanderling::extensions::Extensions;
use sanderling::memory;
use servo::{
    CookieSource, JSValue, LoadStatus, NavigationRequest, ScreenGeometry, Servo, StringRequest,
    WebView, WebViewDelegate, WorldDocumentId, WorldMessage,
};
use url::Url;

use crate::on_screen;
use crate::settings_page;
use crate::window::Window;

const GMAIL: &str = "https://mail.google.com/mail/";
/// Google's cookie for who is signed in. It stays the same for as long as they are.
const SIGNED_IN: &str = "SID";
/// What the user wants to do first goes first.
const START_AFTER: Duration = Duration::from_secs(5);
/// How often to look whether it can start, and later whether it may stay.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long it waits for the user.
const KEEP_FOR: Duration = Duration::from_secs(60 * 60);
/// How long after it has loaded its memory is set aside. Gmail fetches more by itself for a while.
const SETTLED_AFTER: Duration = Duration::from_secs(30);
/// Whether the engine shows its own page about an address that could not be loaded.
const HAS_FAILED: &str = r#"document.documentElement?.id === "sanderling-failed""#;
/// How much memory has to be free, in bytes. Gmail takes about two gigabytes.
const FREE_TO_START: u64 = 3 << 30;
const FREE_TO_STAY: u64 = 1 << 30;

pub struct Ahead {
    home: Url,
    /// Whether the user wants it.
    is_wanted: Cell<bool>,
    /// Whether it has had its turn, or the user has opened Gmail before.
    is_over: Cell<bool>,
    look_at: Cell<Instant>,
    page: RefCell<Option<Page>>,
}

struct Page {
    webview: WebView,
    keeper: Rc<Keeper>,
    /// The window that it was made for. It cannot outlive that.
    window: Rc<Window>,
    signed_in: String,
    since: Instant,
    /// The processes that showed pages before it.
    #[cfg_attr(not(windows), allow(dead_code))]
    others: Vec<u32>,
}

/// What is there for the tab that shows the page now.
pub struct Ready {
    pub webview: WebView,
    pub history: (Vec<Url>, usize),
}

impl Ahead {
    pub fn new(is_wanted: bool) -> Self {
        // For tests, which have no Gmail. Nothing but this computer can take its place.
        let home = std::env::var("SANDERLING_TEST_AHEAD").ok();
        let home = home
            .and_then(|home| Url::parse(&home).ok())
            .filter(|home| home.host_str() == Some("127.0.0.1"));
        Self {
            home: home.unwrap_or_else(|| Url::parse(GMAIL).expect("is an address")),
            is_wanted: Cell::new(is_wanted),
            is_over: Cell::default(),
            look_at: Cell::new(Instant::now() + START_AFTER),
            page: RefCell::default(),
        }
    }

    /// The user has changed the setting. Turning it on counts right away. Returns the page if there
    /// is one that has to go.
    #[must_use]
    pub fn want(&self, is_wanted: bool) -> Option<WebView> {
        if self.is_wanted.replace(is_wanted) == is_wanted {
            return None;
        }
        self.is_over.set(false);
        self.look_at.set(Instant::now());
        self.page.take().map(|page| page.webview)
    }

    /// Whether the page belongs to a window.
    pub fn is_of(&self, window: &Rc<Window>) -> bool {
        (self.page.borrow().as_ref()).is_some_and(|page| Rc::ptr_eq(&page.window, window))
    }

    /// Takes the page away for good.
    #[must_use]
    pub fn end(&self) -> Option<WebView> {
        self.is_over.set(true);
        self.page.take().map(|page| page.webview)
    }

    /// Whether an address is of the same site as the page.
    pub fn is_same_site(&self, url: &Url) -> bool {
        url.origin() == self.home.origin()
    }

    /// The page for an address that the user opens, if it is ready for that.
    pub fn take(&self, servo: &Servo, url: &Url) -> Option<Ready> {
        if self.page.borrow().is_none() || !is_home(&self.home, url) {
            return None;
        }
        let page = self.page.take()?;
        self.is_over.set(true);
        if !self.may_stay(servo, &page) {
            // It goes as it does for a closed tab.
            self.page.replace(Some(page));
            return None;
        }
        Some(Ready {
            webview: page.webview,
            history: page.keeper.history.take(),
        })
    }

    /// The value of the cookie for the user who is signed in.
    fn signed_in(&self, servo: &Servo) -> Option<String> {
        let sites = servo.site_data_manager();
        let cookies = sites.cookies_for_url(self.home.clone(), CookieSource::HTTP);
        let cookie = cookies.iter().find(|cookie| cookie.name() == SIGNED_IN)?;
        Some(cookie.value().to_owned())
    }

    fn may_stay(&self, servo: &Servo, page: &Page) -> bool {
        // Someone who is not signed in gets somewhere else.
        let has_strayed = page.keeper.has_loaded.get().is_some()
            && (page.webview.url())
                .is_some_and(|url| url.scheme() != "about" && !self.is_same_site(&url));
        // Nobody else may see it, and the user should not think that they are still signed in.
        let is_same_user = || self.signed_in(servo).as_deref() == Some(page.signed_in.as_str());
        !page.keeper.has_ended.get() && !has_strayed && is_same_user()
    }

    /// Looks whether something has to be done. `is_calm` is whether the user and the page in view
    /// need nothing now, and `has_tab` whether a tab has loaded the site already. `make` opens a
    /// hidden page.
    pub fn tick(
        &self,
        now: Instant,
        servo: &Servo,
        window: &Rc<Window>,
        extensions: &Rc<Extensions>,
        is_calm: bool,
        has_tab: bool,
        make: impl FnOnce(Url, Rc<Keeper>) -> WebView,
    ) -> Next {
        if !self.is_wanted.get() || (self.is_over.get() && self.page.borrow().is_none()) {
            return Next::Never;
        }
        if has_tab {
            return self.end().map_or(Next::Never, Next::LetGo);
        }
        if self.look_at.get() > now {
            return Next::At(self.look_at.get());
        }
        self.look_at.set(now + LOOK_EVERY);
        let again = Next::At(self.look_at.get());
        let free = memory::available();
        let has_room = |least| free.is_none_or(|free| free >= least);
        if let Some(page) = &*self.page.borrow() {
            let is_kept = !self.is_over.get()
                && page.since + KEEP_FOR > now
                && has_room(FREE_TO_STAY)
                && self.may_stay(servo, page);
            if is_kept {
                let is_due = |loaded_at| loaded_at + SETTLED_AFTER <= now;
                if page.keeper.has_loaded.get().is_some_and(is_due)
                    && !page.keeper.is_set_aside.replace(true)
                {
                    #[cfg(windows)]
                    memory::set_aside_pages_except(&page.others);
                    return Next::Settled(self.look_at.get());
                }
                return again;
            }
        }
        if self.page.borrow().is_some() {
            return self.end().map_or(Next::Never, Next::LetGo);
        }
        if !is_calm || !has_room(FREE_TO_START) {
            return again;
        }
        let Some(signed_in) = self.signed_in(servo) else {
            return again;
        };
        let keeper = Rc::new(Keeper {
            extensions: extensions.clone(),
            window: window.clone(),
            history: RefCell::default(),
            has_loaded: Cell::default(),
            has_ended: Rc::default(),
            is_set_aside: Cell::default(),
        });
        let others = memory::page_processes();
        let webview = make(self.home.clone(), keeper.clone());
        self.page.replace(Some(Page {
            webview,
            keeper,
            window: window.clone(),
            signed_in,
            since: now,
            others,
        }));
        again
    }
}

/// What the window has to do after a look.
pub enum Next {
    Never,
    At(Instant),
    /// The page has loaded, and what that needed can go.
    Settled(Instant),
    LetGo(WebView),
}

/// Whether an address leads to what the page shows: the inbox of the first account.
fn is_home(home: &Url, url: &Url) -> bool {
    if matches!(url.scheme(), "http" | "https")
        && matches!(url.host_str(), Some("gmail.com" | "www.gmail.com"))
    {
        return home.as_str() == GMAIL
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none();
    }
    let trimmed = |url: &Url| url.path().trim_end_matches('/').to_owned();
    let start = trimmed(home);
    let path = trimmed(url);
    let path = path.strip_suffix("/u/0").unwrap_or(&path);
    // These only say where Google's own links are.
    let is_plain = (url.query_pairs()).all(|(name, _)| matches!(&*name, "tab" | "ogbl" | "pli"));
    url.origin() == home.origin()
        && url.username().is_empty()
        && (path == start || path.is_empty())
        && is_plain
        && matches!(url.fragment(), None | Some("" | "inbox"))
}

/// Watches the page as long as nobody sees it. What it asks for is refused, which is what happens
/// to a request that nobody answers: windows, dialogs, passwords, other apps, printing.
pub struct Keeper {
    extensions: Rc<Extensions>,
    window: Rc<Window>,
    history: RefCell<(Vec<Url>, usize)>,
    /// When it had loaded.
    has_loaded: Cell<Option<Instant>>,
    /// Whether it has crashed, closed itself or could not be loaded.
    has_ended: Rc<Cell<bool>>,
    is_set_aside: Cell<bool>,
}

impl WebViewDelegate for Keeper {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        if settings_page::is_own(&request.url) {
            return request.deny();
        }
        request.allow();
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        let is_done = matches!(status, LoadStatus::Complete | LoadStatus::Stopped);
        self.has_loaded.set(is_done.then(Instant::now));
        if status == LoadStatus::Complete {
            let has_ended = self.has_ended.clone();
            webview.evaluate_javascript(HAS_FAILED, move |answer| {
                if answer != Ok(JSValue::Boolean(false)) {
                    has_ended.set(true);
                }
            });
        }
    }

    fn notify_history_changed(&self, _: WebView, urls: Vec<Url>, current: usize) {
        self.history.replace((urls, current));
    }

    fn notify_closed(&self, _: WebView) {
        self.has_ended.set(true);
    }

    fn notify_crashed(&self, _: WebView, _: String, _: Option<String>) {
        self.has_ended.set(true);
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        self.extensions.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.extensions.document_closed(document);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_inbox_is_ready() {
        let home = Url::parse(GMAIL).unwrap();
        let is_home = |url: &str| is_home(&home, &Url::parse(url).unwrap());
        for url in [
            "https://mail.google.com/",
            "https://mail.google.com/mail",
            "https://mail.google.com/mail/",
            "https://mail.google.com/mail/u/0/",
            "https://mail.google.com/mail/u/0/#inbox",
            "https://mail.google.com/mail/?tab=rm&ogbl",
            "https://gmail.com",
            "http://www.gmail.com/",
        ] {
            assert!(is_home(url), "{url}");
        }
        for url in [
            "http://mail.google.com/mail/",
            "https://mail.google.com:444/mail/",
            "https://mail.google.com/mail/u/1/",
            "https://mail.google.com/mail/u/0/#sent",
            "https://mail.google.com/mail/?view=cm&to=a@example.com",
            "https://mail.google.com/chat/",
            "https://gmail.com/about",
            "https://mail.google.com.example.com/mail/",
            "https://example.com/mail/",
        ] {
            assert!(!is_home(url), "{url}");
        }
    }
}
