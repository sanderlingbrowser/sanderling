//! Screen readers and other programs for people who cannot use a screen, a mouse or a keyboard:
//! NVDA, JAWS and Narrator on Windows, VoiceOver on macOS and Orca on Linux.
//!
//! AccessKit speaks to each of the systems. Nothing here runs before such a program asks for
//! something, and pages are not asked to describe themselves until then.

mod describe;
pub mod pages;
mod text;
mod tree;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use accesskit_winit::Adapter;
use servo::accesskit::{
    ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate,
};
use servo::{EventLoopWaker, WebView, WebViewId};
use url::Url;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;

use super::Browser;
use crate::browser::devtools::{Kind, Log};
use pages::Page;
use tree::{Place, Trees, Wish};

/// How often the system hears of changes at most.
const PAUSE: Duration = Duration::from_millis(50);
/// How long `:a11y` waits for the page.
const PATIENCE: Duration = Duration::from_secs(10);

enum Call {
    Start,
    Stop,
    Act(ActionRequest),
}

/// The system calls this from any of its threads.
struct Caller {
    calls: Sender<Call>,
    waker: Box<dyn EventLoopWaker>,
}

impl Caller {
    fn call(&self, call: Call) {
        // Nobody listens any more once the window has closed.
        let _ = self.calls.send(call);
        self.waker.wake();
    }
}

impl Clone for Caller {
    fn clone(&self) -> Self {
        Self {
            calls: self.calls.clone(),
            waker: self.waker.clone_box(),
        }
    }
}

impl ActivationHandler for Caller {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // It has to be put together on the main thread.
        self.call(Call::Start);
        None
    }
}

impl DeactivationHandler for Caller {
    fn deactivate_accessibility(&mut self) {
        self.call(Call::Stop);
    }
}

impl ActionHandler for Caller {
    fn do_action(&mut self, request: ActionRequest) {
        self.call(Call::Act(request));
    }
}

/// What a window has to do with such programs.
pub struct Accessible {
    /// None in a window that nobody sees.
    adapter: Option<Adapter>,
    calls: Receiver<Call>,
    waker: Box<dyn EventLoopWaker>,
    /// Whether a program listens.
    is_wanted: bool,
    trees: Trees,
    pages: HashMap<WebViewId, (WebView, Page)>,
    /// Whether anything can have changed.
    is_due: bool,
    /// When the system heard of changes the last time, and how long that took.
    last: Option<(Instant, Duration)>,
    /// Who wants to read the tree in the developer tools, and since when.
    readers: Vec<(Log, Instant)>,
}

impl Accessible {
    /// Has to come before the window shows.
    pub fn new(
        event_loop: &ActiveEventLoop,
        window: Option<&winit::window::Window>,
        waker: Box<dyn EventLoopWaker>,
    ) -> Self {
        let (sender, calls) = mpsc::channel();
        let caller = Caller {
            calls: sender,
            waker: waker.clone_box(),
        };
        let adapter = window.map(|window| {
            let (start, act) = (caller.clone(), caller.clone());
            Adapter::with_direct_handlers(event_loop, window, start, act, caller)
        });
        Self {
            adapter,
            calls,
            waker,
            is_wanted: false,
            trees: Trees::default(),
            pages: HashMap::new(),
            is_due: false,
            last: None,
            readers: Vec::new(),
        }
    }

    pub fn window_event(&mut self, window: &winit::window::Window, event: &WindowEvent) {
        if let Some(adapter) = &mut self.adapter {
            adapter.process_event(window, event);
        }
    }

    fn is_active(&self) -> bool {
        self.is_wanted || !self.readers.is_empty()
    }

    /// The window has been drawn again, so something may have changed.
    pub fn note_picture(&mut self) {
        if self.is_active() && !self.is_due {
            self.is_due = true;
            self.waker.wake();
        }
    }

    /// Prints what screen readers get from the page, once it is there.
    pub fn read(&mut self, log: Log) {
        self.readers.push((log, Instant::now()));
        self.is_due = true;
    }

    /// The pages in the window have to describe themselves, and those that have gone no longer.
    fn choose(&mut self, webviews: &[WebView]) {
        self.pages.retain(|id, (webview, _)| {
            let stays = webviews.iter().any(|webview| webview.id() == *id);
            if !stays {
                webview.set_accessibility_active(false);
                // What it has said since.
                Page::default().take_news(*id);
            }
            stays
        });
        for webview in webviews {
            self.pages.entry(webview.id()).or_insert_with(|| {
                webview.set_accessibility_active(true);
                (webview.clone(), Page::default())
            });
        }
    }
}

/// What other programs may know of the address of a page.
fn public_address(mut url: Url, is_private: bool) -> Option<String> {
    if is_private || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url.into())
}

impl Browser {
    /// Does what assistive programs ask for, and tells them what has changed. Returns when it wants
    /// to do so again.
    pub(super) fn tick_accessible(&mut self) -> Option<Instant> {
        let calls: Vec<_> = self.accessible.calls.try_iter().collect();
        for call in calls {
            match call {
                Call::Start => {
                    self.accessible.is_wanted = true;
                    self.accessible.is_due = true;
                    self.accessible.trees.send_all();
                    self.accessible.last = None;
                }
                Call::Stop => self.accessible.is_wanted = false,
                Call::Act(request) => self.act_for(request),
            }
        }
        if !self.accessible.is_active() {
            if !self.accessible.pages.is_empty() {
                self.accessible.choose(&[]);
            }
            return None;
        }
        self.tell_accessible()
    }

    fn act_for(&mut self, request: ActionRequest) {
        self.accessible.is_due = true;
        match self.accessible.trees.wish(request) {
            Some(Wish::Interface(key, request)) => {
                self.interface_action(key, &request);
            }
            Some(Wish::Page(request)) => {
                if request.action == servo::accesskit::Action::Focus {
                    self.focus_page();
                }
                self.servo.forward_accessibility_action(request);
            }
            None => {}
        }
    }

    /// The pages that show, the one that has the keys last, and where they are.
    fn pages_in_sight(&self) -> Vec<(WebView, (f64, f64))> {
        let mut pages = Vec::new();
        let corner = |(x, y): (i32, i32)| (f64::from(x), f64::from(y));
        if self.tabs.panel_width() > 0
            && let Some(webview) = self.side_panel.webview()
        {
            pages.push((webview, corner(self.panel_place().page_corner())));
        }
        if let Some(webview) = self.tabs.page() {
            let top = (self.tabs.side_width(), self.tabs.strip_height());
            pages.push((webview, (f64::from(top.0), f64::from(top.1))));
        }
        if self.side_panel.is_focused() {
            pages.rotate_left(1);
        }
        if let Some((webview, place)) = self.popup.as_ref().and_then(|popup| popup.place()) {
            pages.push((webview, corner(place)));
        }
        pages
    }

    fn tell_accessible(&mut self) -> Option<Instant> {
        let in_sight = self.pages_in_sight();
        let webviews: Vec<_> = in_sight
            .iter()
            .map(|(webview, _)| webview.clone())
            .collect();
        self.accessible.choose(&webviews);
        for (id, (_, page)) in &mut self.accessible.pages {
            self.accessible.is_due |= page.take_news(*id);
        }
        if self.accessible.is_due {
            let next = (self.accessible.last)
                .map(|(at, took)| at + (took * 8).max(PAUSE))
                .filter(|next| *next > Instant::now());
            if next.is_some() {
                return next;
            }
            self.accessible.is_due = false;
            self.update_accessible(in_sight);
        }
        self.answer_readers()
    }

    fn update_accessible(&mut self, in_sight: Vec<(WebView, (f64, f64))>) {
        let started = Instant::now();
        let focus = self.interface_focus();
        let items = self.interface_items();
        let title = self.title.clone();
        let in_tab = self.tabs.page().map(|webview| webview.id());
        let mut places = Vec::new();
        for (webview, corner) in in_sight {
            let Some(top) = webview.accesskit_tree_id() else {
                continue;
            };
            let title = webview.page_title().unwrap_or_default();
            // Side panels and the windows of extensions have none.
            let address = (webview.url())
                .filter(|_| in_tab == Some(webview.id()))
                .and_then(|url| public_address(url, crate::private::is_private()))
                .and_then(|address| Some((webview.url_accesskit_tree_id()?, address)));
            places.push(Place {
                webview: webview.id(),
                top,
                corner,
                title,
                address,
            });
        }
        let accessible = &mut self.accessible;
        let mut pages: Vec<_> = Vec::new();
        for (id, (_, page)) in &mut accessible.pages {
            if let Some(index) = places.iter().position(|place| place.webview == *id) {
                pages.push((index, page));
            }
        }
        pages.sort_by_key(|(index, _)| *index);
        let mut pages: Vec<_> = places
            .into_iter()
            .zip(pages.into_iter().map(|(_, page)| page))
            .collect();
        let update = accessible.trees.update(&title, items, focus, &mut pages);
        if let Some(adapter) = &mut accessible.adapter
            && accessible.is_wanted
        {
            adapter.update_if_active(|| update);
        }
        accessible.last = Some((Instant::now(), started.elapsed()));
    }

    /// The page needs a moment to answer.
    fn answer_readers(&mut self) -> Option<Instant> {
        let accessible = &mut self.accessible;
        let (_, since) = accessible.readers.first()?;
        let end = *since + PATIENCE;
        let Some(webview) = self.tabs.page() else {
            for (log, _) in accessible.readers.drain(..) {
                log.answer(false, "Open a page first");
            }
            return None;
        };
        let page = accessible.pages.get(&webview.id()).map(|(_, page)| page);
        let is_there = webview
            .accesskit_tree_id()
            .is_some_and(|top| page.is_some_and(|page| page.has_document(top)));
        if !is_there && Instant::now() < end {
            return Some(end);
        }
        let text = accessible.trees.describe(webview.id()).filter(|_| is_there);
        for (log, _) in accessible.readers.drain(..) {
            match &text {
                Some(text) => {
                    log.add(Kind::Report, text);
                }
                None => log.answer(false, "The page does not answer"),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_for_other_programs() {
        let address = |url, is_private| public_address(Url::parse(url).unwrap(), is_private);
        assert_eq!(
            address("https://me:secret@example.com:81/a?b#c", false).as_deref(),
            Some("https://example.com:81/a?b#c")
        );
        assert_eq!(address("https://example.com/", true), None);
        for url in [
            "file:///home/me",
            "about:blank",
            "data:text/html,a",
            "chrome-extension://a/b",
        ] {
            assert_eq!(address(url, false), None, "{url}");
        }
    }
}
