//! Loads the page behind a link whole before the user clicks the link, in a webview that nobody
//! sees. A click then only has to show it. This is an experiment, and off unless "prepare_pages" in
//! settings.json is on.
//!
//! A tiny model guesses by the movement of the mouse whether the link under it is about to be
//! clicked ([`model`], trained by `tools/next-page`). Nothing of that is stored or sent.
//!
//! Most of the rules for such a page are in the engine, see `engine/servo-net/prepared.rs`: what it
//! writes and sends waits for the click. Here are the others: only links of the same site without
//! parameters, one page at a time, for a short while, and what the page asks the user for is refused.
//! None at all on battery, where data costs money, or if memory gets short ([`means`]).

mod hand;
mod means;
mod model;
mod weights;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use sanderling::extensions::Extensions;
use servo::{
    LoadStatus, NavigationRequest, ScreenGeometry, StringRequest, WebView, WebViewDelegate,
    WorldDocumentId, WorldMessage,
};
use url::Url;

use crate::on_screen;
use crate::window::Window;
use hand::Hand;
use means::Means;

/// How often to see whether the page is still good.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How sure the model has to be.
const SURE: f32 = 0.6;
/// How often to ask it while the mouse is over a link.
const ASK_EVERY: Duration = Duration::from_millis(16);
/// A mouse that rests on a link for longer says nothing new.
const ASK_FOR: Duration = Duration::from_secs(3);
/// How long a page waits for its click.
const KEEP_FOR: Duration = Duration::from_secs(30);
/// How many pages of a tab may be made for nothing in a row. Then its links do something else than
/// to open pages, or the user only points at them.
const WASTED_LIMIT: u32 = 6;

/// How many clicks of a site's links may bring no page, until no more are prepared there.
const SWAPS_LIMIT: u32 = 2;

/// Whether the address only names a page. Parameters can ask for something to be done, except for
/// those that only say where the link was.
pub fn is_plain(url: &Url) -> bool {
    let says_where = |name: &str| {
        const NAMES: [&str; 6] = ["ref", "ref_src", "from", "source", "src", "rw_from"];
        NAMES.contains(&name) || name.starts_with("utm_")
    };
    let is_word = |value: &str| {
        value.len() <= 40 && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    };
    url.username().is_empty()
        && url.query_pairs().count() <= 8
        && url.query_pairs().all(|(name, value)| says_where(&name) && is_word(&value))
}

/// Whether a test wants it, which also hears what happens.
pub fn is_tested() -> bool {
    std::env::var_os("SANDERLING_TEST_NEXT_PAGE").is_some()
}

pub struct NextPage {
    /// What times are counted from.
    start: Instant,
    hand: RefCell<Hand>,
    means: Means,
    /// The link under the mouse, and since when.
    link: RefCell<Option<(Url, Instant)>>,
    /// Whether its page wants the next one to know no more than the site it comes from.
    tells_only_origin: Cell<bool>,
    /// The links of the page that the mouse has been over, and how often.
    visits: RefCell<Vec<(Url, u32)>>,
    /// The page that this is about.
    from: RefCell<Option<Url>>,
    page: RefCell<Option<Page>>,
    wasted: Cell<u32>,
    /// Where the mouse was last, and whether it has moved since the page that shows was opened. One
    /// that still rests where a link was clicked says nothing about the link that is there now.
    place: Cell<(f32, f32)>,
    has_moved: Cell<bool>,
    /// Sites whose links were clicked without another page coming, as they only change the one that
    /// shows, and how often in a row.
    swapping: RefCell<Vec<(url::Origin, u32)>>,
    /// Links that led to something else than a page that can be prepared.
    no_pages: RefCell<Vec<Url>>,
    /// For tests and measurements.
    is_told: bool,
}

pub struct Page {
    pub webview: WebView,
    pub url: Url,
    /// The page with the link.
    pub from: WebView,
    pub keeper: Rc<Keeper>,
    since: Instant,
    /// When the link was clicked, if it was.
    clicked_at: Option<Instant>,
    /// Whether the button went up over the link. The click follows, unless the page takes it.
    is_released: bool,
}

impl NextPage {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            hand: RefCell::new(Hand::new()),
            means: Means::new(),
            link: RefCell::default(),
            tells_only_origin: Cell::default(),
            visits: RefCell::default(),
            from: RefCell::default(),
            page: RefCell::default(),
            wasted: Cell::default(),
            place: Cell::default(),
            has_moved: Cell::default(),
            swapping: RefCell::default(),
            no_pages: RefCell::default(),
            is_told: is_tested(),
        }
    }

    fn time(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.start).as_secs_f64()
    }

    /// The mouse has moved over the page, to this place in its pixels.
    pub fn moved(&self, x: f32, y: f32) {
        if self.place.replace((x, y)) != (x, y) {
            self.has_moved.set(true);
        }
        let now = self.time(Instant::now());
        self.hand.borrow_mut().moved(now, x, y);
    }

    /// The mouse has come to a link that a page may be prepared for, or it has left one. `from` is
    /// the address of the page that it is on.
    pub fn over(&self, from: Option<Url>, link: Option<(Url, bool)>) {
        let now = Instant::now();
        let link = link.map(|(url, tells_only_origin)| {
            self.tells_only_origin.set(tells_only_origin);
            url
        });
        if *self.from.borrow() != from {
            self.visits.borrow_mut().clear();
            self.no_pages.borrow_mut().clear();
            self.has_moved.set(false);
            self.from.replace(from);
        }
        self.hand.borrow_mut().over(self.time(now), link.is_some());
        if let Some(link) = &link {
            let mut visits = self.visits.borrow_mut();
            match visits.iter_mut().find(|(url, _)| url == link) {
                Some((_, count)) => *count += 1,
                None => visits.push((link.clone(), 1)),
            }
        }
        self.link.replace(link.map(|link| (link, now)));
    }

    /// The link that is about to be clicked, if there is one without a page.
    pub fn guess(&self, now: Instant, active: &WebView) -> Option<Url> {
        // The page may have another address by now than when the mouse came to the link.
        if *self.from.borrow() != active.url() {
            return None;
        }
        let (link, _) = self.link.borrow().clone()?;
        if self.wasted.get() >= WASTED_LIMIT
            || !self.has_moved.get()
            || self.only_swaps(&link)
            || self.no_pages.borrow().contains(&link)
            || (self.page.borrow().as_ref())
                .is_some_and(|page| page.url == link || page.clicked_at.is_some())
        {
            return None;
        }
        let visits = self.visits.borrow();
        let visits = visits.iter().find(|(url, _)| *url == link).map_or(1, |(_, count)| *count);
        let inputs = self.hand.borrow_mut().look(self.time(now), visits)?;
        if model::chance(&inputs) < SURE || !self.means.are_enough_to_begin() {
            return None;
        }
        Some(link)
    }

    pub fn tells_only_origin(&self) -> bool {
        self.tells_only_origin.get()
    }

    /// When to come again.
    pub fn next(&self, now: Instant) -> Option<Instant> {
        let page = self.page.borrow();
        if page.as_ref().is_some_and(|page| page.clicked_at.is_some()) {
            return Some(now + ASK_EVERY / 2);
        }
        let asks = self.link.borrow().as_ref().is_some_and(|(link, since)| {
            *since + ASK_FOR > now && page.as_ref().is_none_or(|page| page.url != *link)
        });
        if asks && self.wasted.get() < WASTED_LIMIT {
            return Some(now + ASK_EVERY);
        }
        // A page that is given up should not go on for long.
        page.as_ref().map(|page| (page.since + KEEP_FOR).min(now + LOOK_EVERY))
    }

    /// Returns the one before, which goes.
    #[must_use]
    pub fn put(&self, webview: WebView, url: Url, from: WebView, keeper: Rc<Keeper>) -> Option<WebView> {
        let page = Page {
            webview,
            url,
            from,
            keeper,
            since: Instant::now(),
            clicked_at: None,
            is_released: false,
        };
        self.tell("prepares", &page);
        let before = self.page.replace(Some(page))?;
        self.dropped(&before);
        Some(before.webview)
    }

    /// The left button went up over the page.
    pub fn released(&self) {
        let link = self.link.borrow();
        if let Some(page) = self.page.borrow_mut().as_mut() {
            page.is_released |= link.as_ref().is_some_and(|(link, _)| *link == page.url);
        }
    }

    fn only_swaps(&self, link: &Url) -> bool {
        let swapping = self.swapping.borrow();
        swapping.iter().any(|(site, times)| *site == link.origin() && *times >= SWAPS_LIMIT)
    }

    fn dropped(&self, page: &Page) {
        self.wasted.set(self.wasted.get() + 1);
        self.tell("drops", page);
        if page.is_released && page.clicked_at.is_none() {
            let mut swapping = self.swapping.borrow_mut();
            let site = page.url.origin();
            match swapping.iter_mut().find(|(known, _)| *known == site) {
                Some((_, times)) => *times += 1,
                None => swapping.push((site, 1)),
            }
        }
    }

    /// The user has clicked a link. Returns whether there is a page for it, which the next
    /// [`Self::clicked`] is about.
    pub fn click(&self, from: &WebView, url: &Url) -> bool {
        let mut page = self.page.borrow_mut();
        let Some(page) = page.as_mut().filter(|page| page.is_for(from, url)) else {
            return false;
        };
        page.clicked_at.get_or_insert_with(Instant::now);
        self.tell("is asked for", page);
        true
    }

    /// Takes the page once it was clicked and there is something to show, or nothing will come.
    pub fn clicked(&self) -> Option<Page> {
        let mut page = self.page.borrow_mut();
        let page = page.take_if(|page| {
            page.clicked_at.is_some()
                && (page.is_lost() || page.webview.load_status() != LoadStatus::Started)
        })?;
        self.wasted.set(0);
        self.link.take();
        self.swapping.borrow_mut().retain(|(site, _)| *site != page.url.origin());
        self.tell(if page.is_lost() { "fails" } else { "shows" }, &page);
        Some(page)
    }

    /// Takes a page that nobody has come for. `active` is the page that the user sees.
    #[must_use]
    pub fn stale(&self, now: Instant, active: Option<&WebView>) -> Option<WebView> {
        let page = self.page.borrow_mut().take_if(|page| {
            let is_there = active.is_some_and(|active| active.id() == page.from.id())
                && *self.from.borrow() == page.from.url();
            !is_there
                || (page.clicked_at.is_none() && (page.is_lost()
                        || page.since + KEEP_FOR <= now
                        || !self.means.are_enough_to_keep()))
        })?;
        if page.is_lost() {
            self.no_pages.borrow_mut().push(page.url.clone());
        }
        self.dropped(&page);
        Some(page.webview)
    }

    #[must_use]
    pub fn end(&self) -> Option<WebView> {
        self.link.take();
        self.page.take().map(|page| page.webview)
    }

    fn tell(&self, what: &str, page: &Page) {
        if self.is_told {
            let at = page.since.elapsed().as_millis();
            eprintln!("sanderling: next page {what} {} after {at} ms", page.url.path());
        }
    }
}

impl Page {
    fn is_for(&self, from: &WebView, url: &Url) -> bool {
        self.from.id() == from.id() && self.url == *url && !self.is_lost()
    }

    /// Whether the link has to be followed in the ordinary way.
    pub fn is_lost(&self) -> bool {
        self.keeper.has_ended.get() || !self.webview.is_prepared_page_sound()
    }
}

/// Watches the page as long as nobody sees it. What it asks for is refused, which is what happens
/// to a request that nobody answers: windows, dialogs, passwords, other apps, printing.
pub struct Keeper {
    pub extensions: Rc<Extensions>,
    pub window: Rc<Window>,
    pub history: RefCell<(Vec<Url>, usize)>,
    /// Whether it has crashed, closed itself or wants to go to another site.
    pub has_ended: Cell<bool>,
    pub origin: url::Origin,
}

impl WebViewDelegate for Keeper {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        if request.is_top_level && request.url.origin() != self.origin {
            self.has_ended.set(true);
            return request.deny();
        }
        request.allow();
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
    fn only_plain_addresses_are_prepared() {
        let is_plain = |rest: &str| is_plain(&Url::parse(&format!("https://a.example/{rest}")).unwrap());
        assert!(is_plain("article/some-news"));
        assert!(is_plain("article/some-news?rw_from=featured"));
        assert!(is_plain("article?utm_source=home&utm_medium=top#part"));
        assert!(!is_plain("article?id=1"));
        assert!(!is_plain("article?utm_source=home&action=delete"));
        assert!(!is_plain("article?from=https://b.example/"));
        assert!(!is_plain("article?token"));
        assert!(!is_plain("account?transfer_from=1"));
    }
}
