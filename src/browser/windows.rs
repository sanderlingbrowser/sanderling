//! What all windows of the browser share, and the list of them.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use sanderling::ad_block::AdBlocker;
use sanderling::ad_block::lists::Folders;
use sanderling::downloads::Downloads;
use sanderling::extensions::{self, EmptyTab, Extensions, TabPlace};
use sanderling::proxy::{Proxies, Runner};
use sanderling_voice::Voice;
use servo::{ScreenGeometry, Servo, UserContentManager, WebView, WebViewId};
use servo_url::ImmutableOrigin;
use url::Url;
use winit::dpi::{PhysicalPosition, PhysicalSize};

use super::extension_moves::Moves;
use super::moving_tabs::Travel;
use super::own_key::OwnKey;
use super::updating::{OpenTabs, Restart};
use super::{Browser, permissions, pop_ups};
use crate::avatars::Avatars;
use crate::ahead::Ahead;
use crate::address;
use crate::focus_page;
use crate::appearance::SystemTheme;
use crate::focus::Focus;
use crate::listening::Ear;
use crate::history::{History, News};
use crate::private;
use crate::session::Saved;
use crate::settings::Settings;
use crate::report_page::Problem;
use crate::reader::Reading;
use crate::settings_page::Question;
use crate::tabs::{TabId, Tabs};
use crate::text_size::TextSize;
use crate::updates::Updates;
use sanderling::extensions::Updater;
use crate::usage::Usage;
use crate::permissions::{Kind, stored};
use crate::push::{Around, Push};
use crate::web_notifications::WebNotifications;
use crate::window::Window;

/// How far a new window is from the one that it was opened from.
const STEP: f64 = 30.0;
/// How many closed windows can be opened again.
const MOST_CLOSED: usize = 10;

/// What all windows share. The engine ends when the last of them has closed.
pub struct Shared {
    pub servo: Servo,
    pub extensions: Rc<Extensions>,
    pub proxies: Proxies,
    /// None in private windows and while measuring.
    pub own_key: Option<OwnKey>,
    /// None until there is a window.
    pub proxy_script: RefCell<Option<Runner>>,
    /// Scripts that every page gets.
    pub content: Rc<UserContentManager>,
    pub ad_blocker: Arc<AdBlocker>,
    pub list_folders: Folders,
    /// Those of websites.
    pub notifications: Rc<WebNotifications>,
    pub push: Rc<Push>,
    /// None while measuring, or on a system without a folder for them.
    pub downloads: Option<Downloads>,
    /// None while measuring.
    pub history: Option<Rc<RefCell<History>>>,
    /// None in private windows, while measuring, and if nobody updates this copy.
    pub updates: Option<Updates>,
    /// Those of extensions. None in private windows and while measuring.
    pub extension_updates: Option<Updater>,
    /// None where nobody is counted.
    pub usage: Option<Usage>,
    /// The page that says what is new, if this is the first start after an update. The first window
    /// takes it.
    pub news: Cell<Option<Url>>,
    /// Whether a window is telling the user about that it counts, or has.
    pub is_telling: Cell<bool>,
    /// Reads aloud. None while measuring.
    pub voice: Option<Voice>,
    /// Avatars that the user describes. None if nothing can be kept.
    pub avatars: Option<Avatars>,
    /// The window whose bar belongs to what is being read.
    pub read_by: Cell<Option<u64>>,
    /// The window with the book that is being read, which has buttons of its own.
    pub book_read_by: Cell<Option<u64>>,
    /// Keeps the files of this version while there are private windows.
    pub _in_use: Option<File>,
    /// Once this is there, all windows close.
    pub restart: RefCell<Option<Restart>>,
    pub text_size: Rc<TextSize>,
    pub system_theme: SystemTheme,
    pub windows: Rc<Windows>,
    /// What the windows have asked for since the last turn.
    pub wishes: RefCell<Vec<Wish>>,
    /// The windows that were closed while others stayed, and when, the latest last.
    pub closed: RefCell<Vec<(Saved, Instant)>>,
    /// The window that has changed the settings, and the one that has changed the bookmarks. The
    /// others have not taken them over yet.
    pub settings_from: Cell<Option<u64>>,
    pub bookmarks_from: Cell<Option<u64>>,
    /// What pages for reporting a problem are about, by the number in their address.
    pub problems: RefCell<Vec<(u64, Problem)>>,
    /// Stories that are read as books, and how.
    pub reading: RefCell<Reading>,
    /// What pages with the settings ask, those for reporting a problem, and those with the
    /// memory of each site.
    pub questions: Receiver<Question>,
    /// Whether they show something that has changed since.
    pub are_settings_stale: Cell<bool>,
    /// The page that is loaded before the user opens it.
    pub ahead: Rc<Ahead>,
    /// Whether `next_page` is at work.
    pub prepares_pages: bool,
    /// Extensions on their way from other browsers.
    pub moves: Moves,
    /// The tab that the mouse is taking from one window to another.
    pub travelling: RefCell<Option<Travel>>,
    /// What the user wants to keep to.
    pub focus: Focus,
    /// Lets the user speak instead of typing that.
    pub ear: Ear,
}

pub enum Wish {
    /// A window of the same kind as those of this process.
    Window(Start),
    Private(Option<Url>),
    /// From a private window.
    Normal(Option<Url>),
    /// The tab of a window goes to another one, or to a new one if that is None.
    MoveTab {
        tab: TabId,
        from: u64,
        to: Option<u64>,
    },
    /// Into a new version, with the same tabs in the same windows.
    Restart,
}

/// What a new window starts with.
#[derive(Default)]
pub struct Start {
    /// None opens an empty tab, or what the settings say if it is the first window.
    pub url: Option<Url>,
    /// Tabs that come back.
    pub saved: Option<Saved>,
    /// Whether it opens without any tab, for one that moves in right away.
    pub is_for_tab: bool,
    /// Tabs from before a restart.
    pub reopened: Option<OpenTabs>,
    /// None for the first window.
    pub from: Option<Origin>,
}

/// The window that a new one was opened from.
pub struct Origin {
    pub settings: Settings,
    /// None where the system does not say.
    pub position: Option<PhysicalPosition<i32>>,
    pub size: Option<PhysicalSize<u32>>,
    pub is_maximized: bool,
}

impl Origin {
    /// Moves the place of the window that opens after `count` others.
    pub fn step_on(&mut self, count: i32) {
        if let Some(position) = &mut self.position {
            let step = count * STEP as i32;
            *position = PhysicalPosition::new(position.x + step, position.y + step);
        }
    }
}

/// What has happened in the shared parts since the last turn. Each window takes in all of it.
#[derive(Default)]
pub struct Changes {
    pub has_new_buttons: bool,
    /// Every window shows the notifications of extensions, and those of sites that the system does
    /// not show.
    pub has_new_notices: bool,
    pub has_blocked: bool,
    pub has_update_news: bool,
    pub has_new_downloads: bool,
    /// Pages that have turned out to be downloads.
    pub started_from: Vec<WebViewId>,
    pub news: Vec<News>,
}

impl Shared {
    pub fn take_changes(&self) -> Changes {
        let downloads = self.downloads.as_ref();
        Changes {
            has_new_buttons: self.extensions.take_buttons_changed(),
            has_new_notices: self.extensions.take_notifications_changed()
                | self.notifications.take_changed(),
            has_blocked: self.ad_blocker.take_has_blocked(),
            has_update_news: self.updates.as_ref().is_some_and(Updates::take_changed),
            has_new_downloads: downloads.is_some_and(Downloads::take_changed),
            started_from: downloads.map_or(Vec::new(), Downloads::take_started_from),
            news: (self.history.as_ref()).map_or(Vec::new(), |history| history.borrow_mut().news()),
        }
    }

    pub fn wish(&self, wish: Wish) {
        self.wishes.borrow_mut().push(wish);
    }

    /// Keeps the tabs of a window that closes while others stay.
    pub fn keep_closed(&self, saved: Saved) {
        if saved.tabs.is_empty() {
            return;
        }
        let mut closed = self.closed.borrow_mut();
        if closed.len() == MOST_CLOSED {
            closed.remove(0);
        }
        closed.push((saved, Instant::now()));
    }

    /// Call this when the last window closes, before its pages do.
    pub fn close(&self) {
        // Cookies too.
        self.servo.network_manager().store_http_cache_to_disk();
        if let Some(downloads) = &self.downloads {
            downloads.close();
        }
        self.extensions.stop();
        self.notifications.stop();
        self.proxy_script.take();
    }
}

/// The open windows, as extensions see them.
#[derive(Default)]
pub struct Windows {
    all: RefCell<Vec<(u64, Rc<Tabs>)>>,
    last: Cell<u64>,
    /// The window that was used last.
    current: Cell<u64>,
}

impl Windows {
    pub fn add(&self, tabs: Rc<Tabs>) -> u64 {
        let id = self.last.get() + 1;
        self.last.set(id);
        self.current.set(id);
        self.all.borrow_mut().push((id, tabs));
        id
    }

    pub fn remove(&self, id: u64) {
        let mut all = self.all.borrow_mut();
        all.retain(|(other, _)| *other != id);
        if self.current.get() == id {
            self.current.set(all.last().map_or(0, |(id, _)| *id));
        }
    }

    pub fn current(&self) -> u64 {
        self.current.get()
    }

    pub fn set_current(&self, id: u64) {
        self.current.set(id);
    }

    pub fn list(&self) -> Vec<(u64, Rc<Tabs>)> {
        self.all.borrow().clone()
    }

    fn current_tabs(&self) -> Option<Rc<Tabs>> {
        let current = self.current.get();
        let all = self.all.borrow();
        let found = all.iter().find(|(id, _)| *id == current);
        Some(found?.1.clone())
    }

    /// The window that shows this tab, which has no page yet.
    fn with_empty(&self, key: u64) -> Result<Rc<Tabs>, String> {
        let mut windows = self.list().into_iter();
        let found = windows.find(|(_, tabs)| tabs.empty_key() == Some(key));
        Ok(found.ok_or("There is no such tab.")?.1)
    }

    pub fn with_tab(&self, tab: WebViewId) -> Option<(u64, Rc<Tabs>)> {
        self.list().into_iter().find(|(_, tabs)| tabs.has(tab))
    }
}

impl extensions::Tabs for Windows {
    fn all(&self) -> Vec<WebView> {
        let windows = self.list().into_iter();
        windows.flat_map(|(_, tabs)| tabs.all()).collect()
    }

    fn active(&self) -> Option<WebViewId> {
        self.current_tabs()?.active()
    }

    fn shown(&self) -> Vec<(u64, WebViewId)> {
        let windows = self.list().into_iter();
        windows
            .filter_map(|(id, tabs)| Some((id, tabs.active()?)))
            .collect()
    }

    fn windows(&self) -> (Vec<u64>, u64) {
        let ids = self.all.borrow().iter().map(|(id, _)| *id).collect();
        (ids, self.current.get())
    }

    fn place(&self, tab: WebViewId) -> Option<TabPlace> {
        let (window, tabs) = self.with_tab(tab)?;
        Some(TabPlace {
            window,
            index: tabs.index(tab)?,
            is_active: tabs.active() == Some(tab),
        })
    }

    fn asleep(&self, tab: WebViewId) -> Option<(Url, String)> {
        self.with_tab(tab)?.1.asleep(tab)
    }

    fn open(&self, url: Url, active: bool) -> Result<WebView, String> {
        let tabs = self.current_tabs().ok_or("There is no window.")?;
        extensions::Tabs::open(&*tabs, url, active)
    }

    fn close(&self, tab: WebViewId) -> Result<(), String> {
        let (_, tabs) = self.with_tab(tab).ok_or("There is no such tab.")?;
        extensions::Tabs::close(&*tabs, tab)
    }

    fn is_pinned(&self, tab: WebViewId) -> bool {
        self.with_tab(tab)
            .is_some_and(|(_, tabs)| extensions::Tabs::is_pinned(&*tabs, tab))
    }

    fn set_pinned(&self, tab: WebViewId, is_pinned: bool) -> Result<(), String> {
        let (_, tabs) = self.with_tab(tab).ok_or("There is no such tab.")?;
        extensions::Tabs::set_pinned(&*tabs, tab, is_pinned)
    }

    fn move_to(&self, tab: WebViewId, index: usize) -> Result<(), String> {
        let (_, tabs) = self.with_tab(tab).ok_or("There is no such tab.")?;
        extensions::Tabs::move_to(&*tabs, tab, index)
    }

    fn groups_changed(&self) {
        for (_, tabs) in self.list() {
            tabs.groups_changed();
        }
    }

    /// In its window, which stays where it is.
    fn activate(&self, tab: WebViewId) -> Result<(), String> {
        let (_, tabs) = self.with_tab(tab).ok_or("There is no such tab.")?;
        extensions::Tabs::activate(&*tabs, tab)
    }

    fn key(&self, tab: WebViewId) -> Option<u64> {
        self.with_tab(tab)?.1.key(tab)
    }

    fn empty(&self) -> Vec<EmptyTab> {
        let windows = self.list().into_iter();
        windows
            .filter_map(|(window, tabs)| {
                Some(EmptyTab {
                    key: tabs.empty_key()?,
                    window,
                    index: tabs.active_index(),
                })
            })
            .collect()
    }

    fn fill(&self, key: u64, url: Url) -> Result<(), String> {
        self.with_empty(key)?.load(url);
        Ok(())
    }

    fn close_empty(&self, key: u64) -> Result<(), String> {
        let tabs = self.with_empty(key)?;
        tabs.close(tabs.active_index());
        Ok(())
    }

    fn screen(&self) -> Option<ScreenGeometry> {
        self.current_tabs()?.screen()
    }

    fn search(&self, words: &str) -> Option<Url> {
        address::search(words)
    }

    fn open_popup(&self, extension_id: &str) -> Result<(), String> {
        let tabs = self.current_tabs().ok_or("There is no window.")?;
        tabs.open_popup(extension_id)
    }
}

impl Browser {
    /// Opens a window, of the same kind as this one or a private one. None is an empty tab.
    pub(super) fn open_window(&self, url: Option<Url>, is_private: bool) {
        if is_private && self.shared.focus.is_on() {
            // It would know nothing of the work.
            return self.shared.wish(Wish::Window(self.start(Some(focus_page::address()), None)));
        }
        self.shared.wish(match (is_private, private::is_private()) {
            (true, false) => Wish::Private(url),
            (false, true) => Wish::Normal(url),
            _ => Wish::Window(self.start(url, None)),
        });
    }

    /// Brings back the tabs of a window that has closed.
    pub(super) fn open_saved_window(&self, saved: Saved) {
        self.shared
            .wish(Wish::Window(self.start(None, Some(saved))));
    }

    /// What a window starts with that is opened from this one.
    pub(super) fn start(&self, url: Option<Url>, saved: Option<Saved>) -> Start {
        let window = &self.window;
        let is_maximized = window.is_maximized();
        // A window as large as the screen does not say how large others are to be.
        let is_normal = !is_maximized && window.fullscreen().is_none();
        Start {
            url,
            saved,
            is_for_tab: false,
            reopened: None,
            from: Some(Origin {
                settings: self.settings.clone(),
                position: is_normal.then(|| next_position(window)).flatten(),
                size: is_normal.then(|| window.inner_size()),
                is_maximized,
            }),
        }
    }

    /// Takes over the settings that another window has changed.
    pub(super) fn settings_changed(&mut self, settings: Settings) {
        let zoom = self.tabs.zoom.get();
        self.settings = settings;
        address::set_search(self.settings.search.clone());
        self.zoom_pages(zoom);
        self.resize_interface();
        self.tabs.sleep_after.set(self.settings.sleep_after());
        self.tabs.want_ahead(self.settings.gmail_ahead);
        pop_ups::choose(&self.tabs, &self.settings);
        permissions::choose(&self.tabs, &self.settings);
        self.apply_appearance();
        self.arrange_tabs();
        self.arrange_frame();
        self.panel_settings_changed();
        self.redraw_strip();
    }
}

/// A little to the right and below, or in the corner of the screen if there is no room.
fn next_position(window: &Window) -> Option<PhysicalPosition<i32>> {
    let step = (STEP * window.scale_factor()).round() as i32;
    let position = window.outer_position().ok()?;
    let size = window.outer_size();
    let next = PhysicalPosition::new(position.x + step, position.y + step);
    let Some(screen) = window.current_monitor() else {
        return Some(next);
    };
    let (corner, room) = (screen.position(), screen.size());
    let fits = next.x + size.width as i32 <= corner.x + room.width as i32
        && next.y + size.height as i32 <= corner.y + room.height as i32;
    Some(if fits {
        next
    } else {
        PhysicalPosition::new(corner.x + step, corner.y + step)
    })
}

/// What push messages have to know.
impl Around for Shared {
    fn is_allowed(&self, origin: &ImmutableOrigin) -> bool {
        stored().of_origin(origin, Kind::Notifications) == Some(true)
    }

    fn shown(&self, origin: &ImmutableOrigin) -> u64 {
        self.notifications.shown_by_workers(origin)
    }

    fn is_visible(&self, origin: &ImmutableOrigin) -> bool {
        self.windows.list().iter().any(|(_, tabs)| {
            tabs.url().is_some_and(|url| ImmutableOrigin::new(&url) == *origin)
        })
    }

    fn show_for(&self, scope: &Url) {
        self.notifications.show_for_silent(scope);
    }
}
