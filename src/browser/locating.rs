//! Tells pages where the user is, if they may know. The system is only asked while one of them
//! waits for it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_location::{Following, News, Position, Problem, follow};
use servo::{
    EventLoopWaker, GeolocationDelegate, GeolocationError, GeolocationPositionData,
    GeolocationWatchId, PositionRequest, PositionWatch, WebView, WebViewId,
};
use servo_url::ImmutableOrigin;

use super::{App, Browser, Waker};
use sanderling::flatpak;
use crate::permissions::Kind;

/// How long the system can take to find out.
const PATIENCE: Duration = Duration::from_secs(60);
/// The last news are good enough for a page that asks within this time.
const FRESH: Duration = Duration::from_secs(10);
/// How many wishes a tab can have at a time.
const MOST_WISHES: usize = 64;
/// The name of our desktop entry, without the end.
const APP: &str = "sanderling";

enum Wish {
    Once(PositionRequest),
    /// Until the page ends it.
    Watch(PositionWatch),
}

impl Wish {
    fn origin(&self) -> &ImmutableOrigin {
        match self {
            Self::Once(request) => request.origin(),
            Self::Watch(watch) => watch.origin(),
        }
    }

    fn is_precise(&self) -> bool {
        match self {
            Self::Once(request) => request.options().high_accuracy,
            Self::Watch(watch) => watch.options().high_accuracy,
        }
    }

    fn fail(self, error: GeolocationError) {
        match self {
            Self::Once(request) => request.failure(error),
            Self::Watch(watch) => watch.error(error),
        }
    }
}

struct Waiting {
    page: WebViewId,
    /// Which of the pages that have been in the tab it is. None until it was looked at.
    number: Option<u64>,
    wish: Wish,
    /// Whether it has heard something.
    is_told: bool,
}

/// One for all windows, as tabs go from one to another.
#[derive(Default)]
struct Locating {
    waiting: Vec<Waiting>,
    /// What the system tells, with the number of what was asked for, and whether that is precise.
    following: Option<(u64, bool, Following)>,
    last_id: u64,
    last: Option<(Position, Instant)>,
}

/// None of the numbers' news: the time is over.
type Message = (u64, Option<News>);

struct Channel {
    sender: Sender<Message>,
    receiver: Receiver<Message>,
    waker: Waker,
}

thread_local! {
    static LOCATING: RefCell<Locating> = RefCell::default();
    static CHANNEL: RefCell<Option<Channel>> = const { RefCell::new(None) };
    static IS_USED: Cell<bool> = const { Cell::new(false) };
}

/// Without this nobody gets an answer.
pub(super) fn prepare(waker: Waker) {
    let (sender, receiver) = channel();
    CHANNEL.set(Some(Channel { sender, receiver, waker }));
}

/// What pages ask of the browser.
pub struct Locations;

impl GeolocationDelegate for Locations {
    fn request_position(&self, webview: WebView, request: PositionRequest) {
        add(webview.id(), Wish::Once(request));
    }

    fn start_watch(&self, webview: WebView, watch: PositionWatch) {
        add(webview.id(), Wish::Watch(watch));
    }

    fn stop_watch(&self, _: WebView, id: &GeolocationWatchId) {
        LOCATING.with_borrow_mut(|locating| {
            locating.waiting.retain(|waiting| {
                !matches!(&waiting.wish, Wish::Watch(watch) if watch.id() == *id)
            });
        });
        wake();
    }
}

fn wake() {
    CHANNEL.with_borrow(|channel| {
        if let Some(channel) = channel {
            channel.waker.wake();
        }
    });
}

fn add(page: WebViewId, wish: Wish) {
    LOCATING.with_borrow_mut(|locating| {
        let its = locating.waiting.iter().filter(|waiting| waiting.page == page);
        if its.count() < MOST_WISHES {
            locating.waiting.push(Waiting { page, number: None, wish, is_told: false });
        } else {
            wish.fail(GeolocationError::position_unavailable("The page asks too often."));
        }
    });
    wake();
}

/// Whether a page knows where the user is, or is about to.
pub(super) fn is_locating(page: WebViewId) -> bool {
    LOCATING.with_borrow(|locating| locating.waiting.iter().any(|waiting| waiting.page == page))
}

fn denied() -> GeolocationError {
    GeolocationError::permission_denied("User denied Geolocation")
}

fn data(position: &Position) -> GeolocationPositionData {
    GeolocationPositionData {
        accuracy: position.accuracy,
        latitude: position.latitude,
        longitude: position.longitude,
        altitude: position.altitude,
        altitude_accuracy: position.altitude_accuracy,
        heading: position.heading,
        speed: position.speed,
    }
}

impl Locating {
    /// Takes out the wishes of pages that are gone or may not know any more. `may_know` says so of
    /// a page, with its number, and None if there is no such page.
    fn sort_out(&mut self, may_know: impl Fn(WebViewId, &ImmutableOrigin) -> Option<(u64, bool)>) {
        for mut waiting in std::mem::take(&mut self.waiting) {
            match may_know(waiting.page, waiting.wish.origin()) {
                Some((number, true)) if waiting.number.is_none_or(|its| its == number) => {
                    waiting.number = Some(number);
                    self.waiting.push(waiting);
                }
                _ => waiting.wish.fail(denied()),
            }
        }
    }

    /// Tells a position to all, or only to those that have heard nothing yet.
    fn tell(&mut self, position: &Position, is_news: bool) {
        for mut waiting in std::mem::take(&mut self.waiting) {
            match waiting.wish {
                Wish::Once(request) => request.success(data(position)),
                Wish::Watch(watch) => {
                    if is_news || !waiting.is_told {
                        watch.update(data(position));
                    }
                    waiting.is_told = true;
                    waiting.wish = Wish::Watch(watch);
                    self.waiting.push(waiting);
                }
            }
        }
    }

    /// Nobody gets anything. Returns the pages.
    fn fail(&mut self, error: &GeolocationError) -> Vec<WebViewId> {
        self.following = None;
        self.last = None;
        let all = std::mem::take(&mut self.waiting);
        all.into_iter()
            .map(|waiting| {
                waiting.wish.fail(error.clone());
                waiting.page
            })
            .collect()
    }

    /// Asks the system, or leaves it alone.
    fn arrange(&mut self, channel: &Channel) {
        if self.waiting.is_empty() {
            self.following = None;
            return;
        }
        let is_precise = self.waiting.iter().any(|waiting| waiting.wish.is_precise());
        if self.following.as_ref().is_some_and(|(_, is, _)| *is || !is_precise) {
            return;
        }
        // The other one ends first.
        self.following = None;
        self.last_id += 1;
        let id = self.last_id;
        let (sender, waker) = (channel.sender.clone(), channel.waker.clone());
        let app = flatpak::id();
        let following = follow(app.as_deref().unwrap_or(APP), is_precise, move |news| {
            let _ = sender.send((id, Some(news)));
            waker.wake();
        });
        self.following = Some((id, is_precise, following));
        let (sender, waker) = (channel.sender.clone(), channel.waker.clone());
        thread::spawn(move || {
            thread::sleep(PATIENCE);
            let _ = sender.send((id, None));
            waker.wake();
        });
    }
}

impl App {
    /// Hands what the system has said to the pages that may know it.
    pub(super) fn update_locations(&mut self) {
        CHANNEL.with_borrow(|channel| {
            if let Some(channel) = channel {
                self.update_locations_from(channel);
            }
        });
    }

    fn update_locations_from(&mut self, channel: &Channel) {
        let windows = &self.windows;
        let refused = LOCATING.with_borrow_mut(|locating| {
            locating.sort_out(|page, origin| {
                windows.iter().find_map(|window| window.may_know_place(page, origin))
            });
            let mut refused = None;
            while let Ok((id, news)) = channel.receiver.try_recv() {
                if locating.following.as_ref().is_none_or(|(now, ..)| *now != id) {
                    continue;
                }
                let (error, problem) = match news {
                    Some(Ok(position)) => {
                        locating.last = Some((position, Instant::now()));
                        locating.tell(&position, true);
                        continue;
                    }
                    Some(Err(problem)) => match &problem {
                        Problem::Denied => (denied(), Some(problem)),
                        Problem::Missing => {
                            let error = "This system has no location service.";
                            (GeolocationError::position_unavailable(error), Some(problem))
                        }
                        Problem::Failed(reason) => {
                            eprintln!("sanderling: no location: {reason}");
                            let error = "The location service does not work.";
                            (GeolocationError::position_unavailable(error), Some(problem))
                        }
                    },
                    None if locating.last.is_none() => {
                        let reason = "It took too long.";
                        let problem = Problem::Failed(reason.into());
                        (GeolocationError::position_unavailable(reason), Some(problem))
                    }
                    None => continue,
                };
                let pages = locating.fail(&error);
                refused = refused.or(problem.map(|problem| (pages, problem)));
            }
            if let Some((position, at)) = locating.last
                && at.elapsed() < FRESH
            {
                locating.tell(&position, false);
            }
            locating.arrange(channel);
            if locating.following.is_none() {
                locating.last = None;
            }
            refused
        });
        if let Some((pages, problem)) = refused {
            for window in &mut self.windows {
                for page in &pages {
                    if window.tabs.has(*page) {
                        window.tell_of_no_location(*page, &problem);
                    }
                }
            }
        }
        // The button for the site shows it.
        let is_used = LOCATING.with_borrow(|locating| !locating.waiting.is_empty());
        if IS_USED.replace(is_used) != is_used {
            for window in &mut self.windows {
                window.redraw_strip();
            }
        }
    }
}

impl Browser {
    /// None if the page is not here. Otherwise its number and whether it may know.
    fn may_know_place(&self, page: WebViewId, origin: &ImmutableOrigin) -> Option<(u64, bool)> {
        self.tabs.with_captures(page, |captures, url| {
            let stored = crate::permissions::stored();
            let permission =
                captures.of_page.permission(url.as_ref(), origin, Kind::Location, &stored);
            (captures.page, permission == Some(true))
        })
    }
}

/// For pages in tabs.
pub fn delegate() -> Rc<dyn GeolocationDelegate> {
    Rc::new(Locations)
}
