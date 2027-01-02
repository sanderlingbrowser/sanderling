//! The open tabs, and what Servo tells us about their pages.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use embedder_traits::capture::CaptureKind;
use euclid::Scale;
use sanderling_capture::Access;
use servo_url::ImmutableOrigin;
use sanderling::ad_block::{AdBlocker, site};
use sanderling::extensions::{self, Extensions, SCHEME};
use net_traits::pub_domains::reg_suffix;
use sanderling::{crashes, memory, spelling};
use sanderling::pop_ups::Gate;
use servo::accesskit::TreeUpdate;
use servo::spelling::SpellingAnswer;
use servo::small_window::SmallWindowMessage;
use servo::user_contents::UserScriptWorld;
use servo::{
    AllowOrDenyRequest, AuthenticationRequest, CaptureDevicesRequest, CaptureRequest, CreateNewWebViewRequest, Cursor, DevicePoint, EmbedderControl,
    EmbedderControlId, GenericCallback, InputEventId, InputEventResult, JSValue, LoadStatus, MouseLeftViewportEvent,
    NavigationRequest, Notification, NotificationId, OutsideLink, PasskeyRequest, PermissionFeature, PermissionRequest, RenderingContext, ScreenGeometry, Servo, StringRequest, Theme,
    UserContentManager, UserScript, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WindowRenderingContext, WorldDocumentId, WorldMessage,
};
use serde_json::Value;
use url::Url;
use vello_cpu::Pixmap;
#[cfg(windows)]
use winit::dpi::PhysicalPosition;
use winit::dpi::PhysicalSize;

use crate::ahead::{Ahead, Next};
use crate::browser::permissions::Wish;
use crate::browser::{DragAnswer, accessible, locating};
use crate::capture::{self, Captures};
use crate::capture_sign;
use crate::film_places;
use crate::focus;
use crate::next_page::{self, NextPage};
use crate::full_screen_note;
use crate::history;
use crate::driver::{console_event, dialog_event};
use crate::inspect::{self, Inspector};
use crate::no_sandbox;
use crate::on_screen;
use crate::model_page::making;
use crate::permissions::{self, Kind};
use crate::picture;
use crate::session::{Saved, SavedTab};
use crate::{reader, settings_page};
use crate::strip::{self, TabGroup, TabView};
use crate::tab_color::TabColor;
use crate::web_notifications::WebNotifications;
use crate::window::Window;

/// How long after a click a page that goes elsewhere is taken to follow it.
const OPENING_LIMIT: Duration = Duration::from_secs(5);
/// How many blocked windows of a page can be opened from the menu.
const MOST_BLOCKED: usize = 8;
/// How many wishes for cameras and such a page can have before the browser looks at them.
const MOST_REQUESTS: usize = 4;
/// How long the strip shows that a clicked link is being followed without any answer from there.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// The same while the page has not said yet whether the click leads anywhere. Many pages take a
/// while for that, but the click has to show at once.
const CLICK_LIMIT: Duration = Duration::from_millis(400);
/// How many pages before and after the one in view are kept whole, if each is in a webview of its own.
const NEIGHBOURS: usize = 2;
/// What a sleeping tab holds instead of its page. The engine then keeps only the address, the data
/// of the session and what the page has put in its history. constellation.rs has the same address.
const ASLEEP: &str = "about:blank#sanderling-asleep";
/// How long a tab that nobody looks at stays awake at most when the computer is short of memory, and
/// how often to look whether it is.
const SLEEP_SOON: Duration = Duration::from_secs(60);
const LOOK_FOR_ROOM: Duration = Duration::from_secs(30);
/// How long after a page has gone or been left its memory is given back. That takes a moment, so it
/// also waits until the user has done nothing for as long as `CALM`.
const RELEASE_AFTER: Duration = Duration::from_secs(4);
const CALM: Duration = Duration::from_secs(2);
/// How long pages have to draw nothing before the textures go that are only needed for drawing. That
/// is quick, and so is making them again.
const REST_AFTER: Duration = Duration::from_secs(3);
/// How long the one picture that this causes may take.
const SETTLING: Duration = Duration::from_millis(500);
/// While the page in view is loading, that would hold it up, so it waits up to this much longer.
const RELEASE_LIMIT: Duration = Duration::from_secs(20);
/// Answers with where a page is scrolled to and where its films are, or with null if it has something
/// that would be lost. PLACES stands for [`film_places::PLACES`]. Is called with whether the browser knows of a press or a drop, see [`Tab::was_pressed`].
const MAY_SLEEP: &str = r#"((wasPressed) => {
  const isEdited = (field) => {
    if (field.type === "hidden" || field.type === "submit" || field.type === "button") return false;
    if (field.type === "checkbox" || field.type === "radio") return field.checked !== field.defaultChecked;
    if (field.type === "file") return field.files.length > 0;
    return field.value !== field.defaultValue;
  };
  // Scripts change fields too, and many wait for `beforeunload` only to count visits. Without a click
  // or a key there is nothing of the user's, and browsers do not ask before they leave such a page.
  // The page does not know of clicks in frames of other sites, or of files that were dropped on it.
  const isUsed = wasPressed || (navigator.userActivation?.hasBeenActive ?? true);
  const wouldLose = window.opener || document.designMode === "on" ||
    (isUsed && (window.onbeforeunload ||
      [...document.querySelectorAll("input, textarea")].some(isEdited))) ||
    document.querySelector("[contenteditable]:focus");
  const isHeard = (media) => !media.paused && !media.ended && !media.muted && media.volume > 0;
  if (wouldLose) return null;
  return [...document.querySelectorAll("audio, video")].some(isHeard) ? "later" : [scrollX, scrollY, PLACES];
})"#;
/// How long a page has to stay before it counts as visited. Many only lead on to another.
const VISIT_AFTER: Duration = Duration::from_secs(1);
/// How long after that a page can change its title in the history. Some never stop. A page that
/// builds itself with scripts does it once it has loaded.
const SETTLED_AFTER: Duration = Duration::from_secs(30);
/// Answers with the address, whether the page only says that it could not be loaded, the title, and
/// what the page says about itself, and whether it has a story to read.
const ABOUT: &str = r#"(() => {
  // The engine's own pages about that have it.
  const failed = document.documentElement?.id === "sanderling-failed";
  const about = new Set();
  for (const name of ["og:site_name", "description", "og:description", "keywords"]) {
    const found = document.querySelector(`meta[name="${name}" i], meta[property="${name}" i]`);
    const content = String(found?.content ?? "").replace(/\s+/g, " ").trim().slice(0, 300);
    if (content && !(name === "og:description" && about.has(content))) about.add(content);
  }
  // Whether there is a story to read as a book: several long paragraphs. Front pages have only short
  // ones. This looks at no styles and no places, as pages are busy now.
  let story = 0;
  if (location.pathname !== "/") {
    const paragraphs = document.getElementsByTagName("p");
    for (let index = 0; index < Math.min(paragraphs.length, 500) && story < 30; index++) {
      const length = paragraphs[index].textContent.trim().length;
      if (length > 140 && !paragraphs[index].closest("nav, footer, aside, form, li")) story += Math.sqrt(length - 140);
    }
  }
  return [location.href, failed, String(document.title).slice(0, 500), [...about].join(" ").slice(0, 400), story >= 30];
})()"#;
/// How many closed tabs can be opened again.
const CLOSED_LIMIT: usize = 20;

/// The part of the window below the strip, and beside the list of tabs if that is at the side.
/// Pages draw straight into the window, which saves a picture as large as the window. OpenGL counts
/// from the bottom, so what is above needs only a smaller size.
pub struct PageArea {
    pub window: Rc<WindowRenderingContext>,
    /// The system's window, which must not go before the engine has stopped drawing on it.
    _system_window: Rc<Window>,
    size: Cell<PhysicalSize<u32>>,
    left: Cell<u32>,
    /// None leaves it to a timer.
    frames: Option<Rc<dyn servo::RefreshDriver>>,
}

impl PageArea {
    pub fn new(window: Rc<WindowRenderingContext>, system_window: Rc<Window>) -> Self {
        let size = system_window.inner_size();
        Self {
            window,
            _system_window: system_window,
            size: Cell::new(size),
            left: Cell::new(0),
            #[cfg(windows)]
            frames: crate::frames::Frames::new()
                .ok()
                .map(|frames| Rc::new(frames) as _),
            #[cfg(not(windows))]
            frames: None,
        }
    }
}

impl RenderingContext for PageArea {
    fn prepare_for_rendering(&self) {
        self.window.prepare_for_rendering();
    }

    fn read_to_image(&self, area: servo::DeviceIntRect) -> Option<servo::RgbaImage> {
        let corner = euclid::vec2(self.left.get() as i32, 0);
        self.window.read_to_image(area.translate(corner))
    }

    fn left(&self) -> u32 {
        self.left.get()
    }

    fn size(&self) -> PhysicalSize<u32> {
        self.size.get()
    }

    fn resize(&self, size: PhysicalSize<u32>) {
        self.size.set(size);
    }

    fn present(&self) {
        self.window.present();
    }

    fn make_current(&self) -> Result<(), surfman::Error> {
        self.window.make_current()
    }

    fn gleam_gl_api(&self) -> Rc<dyn gleam::gl::Gl> {
        self.window.gleam_gl_api()
    }

    fn glow_gl_api(&self) -> Arc<glow::Context> {
        self.window.glow_gl_api()
    }

    fn get_proc_address(&self, name: &str) -> *const c_void {
        self.window.get_proc_address(name)
    }

    fn refresh_driver(&self) -> Option<Rc<dyn servo::RefreshDriver>> {
        self.frames.clone()
    }
}

/// Tabs that nobody has looked at for a while sleep, so that their pages take no memory.
#[derive(Clone, Copy, Default, PartialEq)]
enum Sleep {
    #[default]
    Awake,
    /// The page has been asked whether it can.
    Asked,
    /// `ASLEEP` is loading.
    Falling,
    Asleep,
    /// The page is coming back. Since then something has begun to load, or not yet.
    Waking { has_begun: bool },
}

impl Sleep {
    /// What a page says about loading and the address of its tab come on different ways, so either
    /// can be first. Whether a page that `status` was about counts only now that the tab has got
    /// its address, and has to be looked at again.
    fn missed(self, is_empty: bool, status: LoadStatus) -> bool {
        let is_done = matches!(status, LoadStatus::Complete | LoadStatus::Stopped);
        match self {
            Self::Awake | Self::Asked | Self::Asleep => false,
            Self::Falling => is_empty && is_done,
            // Otherwise, the status is still that of `ASLEEP`.
            Self::Waking { has_begun } => !is_empty && has_begun,
        }
    }
}

/// When a tab that was left at `left_at` sleeps, and when to look again whether the computer has
/// become short of memory.
fn bedtime(
    left_at: Instant,
    sleep_after: Duration,
    is_short: bool,
    now: Instant,
) -> (Instant, Instant) {
    let soonest = left_at + sleep_after.min(SLEEP_SOON);
    let sleeps_at = if is_short {
        soonest
    } else {
        left_at + sleep_after
    };
    (sleeps_at, soonest.max(now + LOOK_FOR_ROOM))
}

impl Tab {
    /// Whether the user has pressed something on the page that is there now, also in a frame, or has
    /// dropped files on it.
    fn was_pressed(&self) -> bool {
        self.pressed_on.is_some() && self.pressed_on == self.url
    }

    /// Whether the browser knows of nothing that keeps it awake. Its page has to be asked too.
    fn can_sleep(&self) -> bool {
        let is_site = (self.url.as_ref()).is_some_and(|url| url.scheme().starts_with("http"));
        self.left_at.is_some()
            && self.sleep == Sleep::Awake
            && self.has_page
            && is_site
            && !self.is_loading
            && !self.must_stay
            && !self.captures.is_busy()
            && !self.has_film_outside
            && !self.is_lively
    }
}

/// Stays the same while the tabs move and others close.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub struct TabId(u64);

/// What the page with the memory of each site shows of a tab.
#[derive(Clone, Debug)]
pub struct OpenTab {
    pub id: TabId,
    /// None if its page is not loaded.
    pub page: Option<WebViewId>,
    pub url: Option<Url>,
    pub name: String,
}

#[derive(Default)]
pub struct Tab {
    id: TabId,
    /// None until there is something to show, so that an empty tab costs nothing.
    webview: Option<WebView>,
    url: Option<Url>,
    title: String,
    icon: Option<Arc<Pixmap>>,
    /// What the user has given it by double clicks.
    color: Option<TabColor>,
    is_loading: bool,
    /// When its page had loaded.
    loaded_at: Option<Instant>,
    /// Whether another page is to come, whatever the one that is there does.
    is_leaving: bool,
    /// Why there is no page, if the sandbox does not work.
    no_sandbox: Option<String>,
    /// The number of the crash that ended its page.
    crash: Option<u64>,
    /// Whether the `<head>` of the page that loads is there.
    has_head: bool,
    /// Until when the strip shows that the user has clicked a link, if nothing else happens.
    asking_until: Option<Instant>,
    /// Whether a link opened it, and not the user for typing in an address.
    is_from_link: bool,
    /// Whether it has ever shown anything.
    has_page: bool,
    /// Whether its page loads only once the tab is chosen.
    is_waiting: bool,
    /// Whether it is one of the small ones that stay in front of the others.
    is_pinned: bool,
    sleep: Sleep,
    /// When the tab was left. None while it is the active one.
    left_at: Option<Instant>,
    /// Whether the user has typed into the page, or it is connected to one in another tab.
    must_stay: bool,
    /// Whether the page has changed its title since the tab was left, as those with messages do. Its
    /// first titles do not count.
    is_lively: bool,
    /// Where to scroll to once the page is back.
    scrolled_to: Option<(f64, f64)>,
    /// Where the films of the page with this address were, see [`film_places`].
    films: Option<(Url, String)>,
    /// The addresses in the page's history, and which of them it is at.
    history: (Vec<Url>, usize),
    /// When it came to something that is not in the user's history yet.
    arrived_at: Option<Instant>,
    /// The address that was noted last for the user's history, and when.
    noted: Option<(Url, Instant)>,
    /// Whether the user has typed or chosen the address that it goes to.
    is_chosen: bool,
    /// Whether its page may open windows now.
    gate: Gate,
    /// The page that last got a click or a key.
    pressed_on: Option<Url>,
    /// What it wanted to open and may not.
    blocked: Blocked,
    protected: Protected,
    /// The page that opened it, until the user does something in it.
    opener: Option<Opener>,
    /// Whether it has led to another app since the user last did something in it. It cannot do so
    /// again until then.
    has_led_to_app: bool,
    /// The cameras, microphones and screens of its page.
    captures: Captures,
    /// What was here before a page that `next_page` had prepared, for going back. Its history is
    /// before that of this one.
    behind: Option<Box<Tab>>,
    /// The other way round, after going back.
    beyond: Option<Box<Tab>>,
    /// Whether the small window shows a film of it, so that it must not fall asleep.
    has_film_outside: bool,
    /// The page that has a story to read, as long as the tab is there.
    story_at: Option<Url>,
    /// What puts the films that play on it into the small window, the newest last.
    film_offers: Vec<(u64, GenericCallback<()>)>,
}

/// More than that no page needs to have.
const MOST_FILM_OFFERS: usize = 32;

/// An address that is for another app. The user has not agreed to it yet.
pub struct AppLink {
    /// The page to ask on, if the tab has one.
    pub page: Option<WebViewId>,
    pub url: Url,
    /// The site that leads there. None if that is not known, as for a page in a sandboxed frame.
    pub from: Option<Url>,
    /// Whether the user has typed or chosen it in the browser itself.
    pub is_from_user: bool,
}

/// The windows that a page may not open.
#[derive(Clone, Default)]
pub struct Blocked {
    pub count: usize,
    /// The first of those that can be opened after all, each once.
    pub urls: Vec<Url>,
    /// Whether the user has to be told, because it may not have been advertising.
    is_news: bool,
    is_told: bool,
}

struct Opener {
    tab: TabId,
    url: Url,
}

/// What a tab adds to the user's history.
pub enum Seen {
    Visit {
        url: Url,
        title: String,
        about: String,
        is_typed: bool,
    },
    /// Something new about the page of the visit before.
    Describe {
        url: Url,
        title: String,
        about: String,
    },
}

impl Tab {
    /// Where its page is, and not where it may be going.
    fn page_url(&self) -> Option<Url> {
        self.webview.as_ref()?.url()
    }

    fn is_asking(&self) -> bool {
        self.is_leaving
            || (self.asking_until).is_some_and(|asking_until| Instant::now() < asking_until)
    }

    /// Not yet while a click may still lead nowhere, or the button would flicker.
    fn can_stop(&self) -> bool {
        let is_on_its_way = |until| until > Instant::now() + CLICK_LIMIT;
        self.is_loading || self.is_leaving || self.asking_until.is_some_and(is_on_its_way)
    }

    /// It is not known how much is still to come, so this only shows what has been reached. It is
    /// never empty while something happens: a click has to show at once.
    fn progress(&self) -> f64 {
        if self.is_asking() {
            0.2
        } else if self.is_loading && self.has_head {
            0.8
        } else if self.is_loading {
            0.4
        } else {
            0.0
        }
    }
}

pub enum PasskeyNews {
    Asked(WebViewId, PasskeyRequest),
    Cancelled(WebViewId),
}

pub struct Tabs {
    pub devtools_open: Cell<bool>,
    pub console: RefCell<Option<crate::browser::devtools::Log>>,
    pub document_generation: Cell<u64>,
    /// For the developer tools.
    pub inspector: Inspector,
    /// What pages have said for the focus mode: the tab, its address and the answer.
    pub focus_answers: RefCell<Vec<(WebViewId, Url, String)>>,
    /// How wide the user has made the developer tools.
    pub devtools_wanted: Cell<Option<f64>>,
    this: Weak<Self>,
    servo: Servo,
    window: Rc<Window>,
    area: Rc<PageArea>,
    /// Scripts that every page gets.
    content: Rc<UserContentManager>,
    extensions: Rc<Extensions>,

    /// Never empty, except when the browser is closing.
    tabs: RefCell<Vec<Tab>>,
    active: Cell<usize>,
    last_id: Cell<u64>,
    /// The tabs that were looked at, the latest first. Some may have closed.
    recent: RefCell<Vec<TabId>>,
    /// The tabs that Ctrl+Tab goes through while Ctrl is held, and where it is.
    cycle: RefCell<Option<(Vec<TabId>, usize)>>,
    /// Closed tabs and when they were closed, the latest last.
    closed: RefCell<Vec<(SavedTab, Instant)>>,
    /// Pages whose tabs have closed. They are dropped once Servo is not in the middle of
    /// something.
    leaving: RefCell<Vec<WebView>>,

    /// Set when the strip shows something that has changed.
    pub is_changed: Cell<bool>,
    /// What `sanderling_media::capture::changes` said last.
    captures_seen: Cell<u64>,
    /// Set when another tab or page has taken the place of the one that was shown.
    pub is_switched: Cell<bool>,
    /// Set when there is something new to draw.
    pub is_frame_ready: Cell<bool>,
    /// When the first page had loaded.
    pub loaded_at: Cell<Option<Instant>>,
    pub last_input: Cell<Option<Instant>>,
    /// The link under the mouse.
    pub link: RefCell<Option<Url>>,
    /// The extension whose popup is to open.
    pub popup_wanted: RefCell<Option<String>>,
    pub is_popup_open: Cell<bool>,
    ad_blocker: Arc<AdBlocker>,
    notifications: Rc<WebNotifications>,
    /// Whether pages need a click to open a window.
    pub blocks_pop_ups: Cell<bool>,
    /// The sites that do not. See [`site`].
    pub pop_ups_allowed_on: RefCell<Vec<String>>,
    /// Lists, dialogs and such that pages have asked for, and those they no longer want.
    pub controls: RefCell<Vec<(WebViewId, EmbedderControl)>>,
    pub hidden_controls: RefCell<Vec<EmbedderControlId>>,
    /// What the pages that extensions control have on the screen and wait for, as
    /// `Page.javascriptDialogOpening` has it.
    pub dialogs: RefCell<HashMap<WebViewId, Value>>,
    /// The text for each that was accepted.
    pub accepted_dialogs: RefCell<HashMap<WebViewId, String>>,
    /// What extensions answer: whether they accept, and a text.
    pub dialog_answers: RefCell<Vec<(WebViewId, bool, Option<String>)>>,
    /// Pages whose servers ask for a name and a password.
    pub sign_in_requests: RefCell<Vec<(WebViewId, AuthenticationRequest)>>,
    /// Passkeys that pages have asked for, and those they no longer want.
    pub passkey_news: RefCell<Vec<PasskeyNews>>,
    /// Pages that want cameras, microphones or screens, with `Captures::page` of when they asked.
    pub capture_requests: RefCell<Vec<(WebViewId, u64, CaptureRequest)>>,
    /// Pages that want something else that the user has to allow.
    pub permission_wishes: RefCell<Vec<Wish>>,
    /// Whether the strip says that one of the pages has something. Call `resize` after changing it.
    pub shows_capture: Cell<bool>,
    /// Links for other apps, which the user has to be asked about.
    pub app_links: RefCell<Vec<AppLink>>,
    /// Pages that want to go elsewhere and would lose something.
    pub unload_requests: RefCell<Vec<(WebViewId, AllowOrDenyRequest)>>,
    /// A page that has asked to be printed.
    pub print_request: Cell<Option<WebViewId>>,
    /// The key that saves the page, which gets it first and may do something else with it.
    pub save_key: Cell<Option<InputEventId>>,
    pub is_save_wanted: Cell<bool>,
    /// The Tab key, which the page gets first, and whether it goes forward.
    pub tab_key: Cell<Option<(InputEventId, bool)>>,
    /// The page had nothing more in that direction.
    pub left_page: Cell<Option<bool>>,
    /// The event about dragged files that the browser waits for, and what came of it.
    pub awaited_drag: Cell<Option<InputEventId>>,
    pub drag_answer: Cell<Option<DragAnswer>>,
    /// Whether the active page fills the screen.
    pub is_fullscreen: Cell<bool>,
    /// Since when a page has it, until the note about that is gone.
    filled_since: Cell<Option<Instant>>,
    /// Whether the strip has the bookmarks bar. Call `resize` after changing it.
    pub shows_bookmarks: Cell<bool>,
    /// How much of the window the list of tabs at the side takes, before scaling. None if the tabs
    /// are at the top. Call `resize` after changing it.
    pub side: Cell<Option<f64>>,
    /// The width of the side panel of an extension, before scaling. None if there is none. Call
    /// `resize` after changing it.
    pub panel: Cell<Option<f64>>,
    /// The page in it.
    pub panel_page: Cell<Option<WebViewId>>,
    /// Pages that have a new icon, with their addresses.
    pub new_icons: RefCell<Vec<(Url, WebView)>>,
    /// Where the tabs have been.
    pub seen: RefCell<Vec<Seen>>,
    theme: Cell<Theme>,
    /// How large new pages are, where 1 is normal.
    pub zoom: Cell<f32>,
    /// The page that is loaded before the user opens it. All windows share it.
    pub ahead: OnceCell<Rc<Ahead>>,
    /// Prepares the page behind a link before the click, if the user wants that.
    pub next_page: OnceCell<NextPage>,
    /// How long tabs stay awake without being looked at. None is for ever.
    pub sleep_after: Cell<Option<Duration>>,
    /// What pages have said about the small window since the last turn.
    pub small_windows: RefCell<Vec<(WebViewId, u64, SmallWindowMessage)>>,
    /// When to give memory back to the system.
    release_at: Cell<Option<Instant>>,
    /// When a page last drew something, until the memory that this took is given back.
    drew_at: Cell<Option<Instant>>,
    /// When that was last done, which paints once more.
    rested_at: Cell<Option<Instant>>,
    /// When the user last touched the window, also only by moving the mouse over it.
    used_at: Cell<Instant>,
    /// For tests: when to write down next what takes the memory.
    report_at: Cell<Option<Instant>>,
}

impl Tabs {
    pub fn new(
        servo: Servo,
        window: Rc<Window>,
        area: Rc<PageArea>,
        content: Rc<UserContentManager>,
        extensions: Rc<Extensions>,
        ad_blocker: Arc<AdBlocker>,
        notifications: Rc<WebNotifications>,
        theme: Theme,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            devtools_open: Cell::default(),
            console: RefCell::default(),
            document_generation: Cell::default(),
            inspector: Inspector::new(content.clone()),
            focus_answers: RefCell::default(),
            devtools_wanted: Cell::default(),
            this: this.clone(),
            servo,
            window,
            area,
            content,
            extensions,
            tabs: RefCell::default(),
            active: Cell::default(),
            last_id: Cell::default(),
            recent: RefCell::default(),
            cycle: RefCell::default(),
            closed: RefCell::default(),
            leaving: RefCell::default(),
            is_changed: Cell::new(true),
            captures_seen: Cell::default(),
            is_switched: Cell::new(true),
            is_frame_ready: Cell::default(),
            loaded_at: Cell::default(),
            last_input: Cell::default(),
            link: RefCell::default(),
            popup_wanted: RefCell::default(),
            is_popup_open: Cell::default(),
            ad_blocker,
            notifications,
            blocks_pop_ups: Cell::new(true),
            pop_ups_allowed_on: RefCell::default(),
            controls: RefCell::default(),
            hidden_controls: RefCell::default(),
            dialogs: RefCell::default(),
            accepted_dialogs: RefCell::default(),
            dialog_answers: RefCell::default(),
            sign_in_requests: RefCell::default(),
            passkey_news: RefCell::default(),
            capture_requests: RefCell::default(),
            permission_wishes: RefCell::default(),
            shows_capture: Cell::default(),
            app_links: RefCell::default(),
            unload_requests: RefCell::default(),
            print_request: Cell::default(),
            save_key: Cell::default(),
            is_save_wanted: Cell::default(),
            tab_key: Cell::default(),
            left_page: Cell::default(),
            awaited_drag: Cell::default(),
            drag_answer: Cell::default(),
            is_fullscreen: Cell::default(),
            filled_since: Cell::default(),
            shows_bookmarks: Cell::default(),
            side: Cell::default(),
            panel: Cell::default(),
            panel_page: Cell::default(),
            new_icons: RefCell::default(),
            seen: RefCell::default(),
            theme: Cell::new(theme),
            zoom: Cell::new(1.0),
            ahead: OnceCell::default(),
            next_page: OnceCell::default(),
            sleep_after: Cell::default(),
            small_windows: RefCell::default(),
            release_at: Cell::default(),
            drew_at: Cell::default(),
            rested_at: Cell::default(),
            used_at: Cell::new(Instant::now()),
            report_at: Cell::new(memory::report_file().map(|_| Instant::now())),
        })
    }

    // Looking

    pub fn count(&self) -> usize {
        self.tabs.borrow().len()
    }

    pub fn active_index(&self) -> usize {
        self.active.get()
    }

    /// The page on the screen, if the active tab has one.
    pub fn page(&self) -> Option<WebView> {
        self.tabs.borrow().get(self.active.get())?.webview.clone()
    }

    /// One of the pages, also if its tab is hidden.
    pub fn any_page(&self) -> Option<WebView> {
        let tabs = self.tabs.borrow();
        tabs.iter().find_map(|tab| tab.webview.clone())
    }

    pub fn url(&self) -> Option<Url> {
        self.url_at(self.active.get())
    }

    pub fn url_at(&self, index: usize) -> Option<Url> {
        self.tabs.borrow().get(index)?.url.clone()
    }

    pub fn list(&self) -> Vec<OpenTab> {
        let tabs = self.tabs.borrow();
        let tabs = tabs.iter().map(|tab| OpenTab {
            id: tab.id,
            page: tab.webview.as_ref().map(WebView::id),
            url: tab.url.clone(),
            name: name(tab),
        });
        tabs.collect()
    }

    pub fn id_at(&self, index: usize) -> Option<TabId> {
        Some(self.tabs.borrow().get(index)?.id)
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.borrow().iter().position(|tab| tab.id == id)
    }

    /// What it takes to open the same tabs again.
    pub fn saved(&self) -> Saved {
        let mut saved = Saved {
            is_open: self.count() > 0,
            ..Saved::default()
        };
        for (index, tab) in self.tabs.borrow().iter().enumerate() {
            if index == self.active.get() {
                saved.active = saved.tabs.len();
            }
            let url = tab.url.clone().filter(|url| url.scheme() != "about");
            let Some(mut url) = url else { continue };
            // Passwords do not belong on the disk.
            let _ = url.set_password(None);
            let title = name(tab);
            saved.tabs.push(SavedTab {
                url,
                title,
                color: tab.color,
                is_pinned: tab.is_pinned,
            });
        }
        saved
    }

    /// The same for a window that closes. If that is because its last tab was closed, it is that
    /// tab.
    pub fn saved_before_closing(&self) -> Saved {
        let mut saved = self.saved();
        if self.count() == 0
            && let Some((tab, _)) = self.closed.borrow().last()
        {
            saved.tabs.push(tab.clone());
        }
        saved
    }

    pub fn title(&self) -> String {
        let tabs = self.tabs.borrow();
        tabs.get(self.active.get()).map(name).unwrap_or_default()
    }

    /// Why the active tab has no page, if the sandbox does not work.
    pub fn no_sandbox(&self) -> Option<String> {
        let tabs = self.tabs.borrow();
        tabs.get(self.active.get())?.no_sandbox.clone()
    }

    /// The crash that ended the page of the active tab. Each has a number of its own.
    pub fn crash(&self) -> Option<u64> {
        let tabs = self.tabs.borrow();
        let active = tabs.get(self.active.get())?;
        active.crash.filter(|_| active.webview.is_none())
    }

    /// Shows which tabs extensions capture. Call this often. Returns whether there is something new.
    pub fn look_for_captures(&self) -> bool {
        let changes = sanderling_media::capture::changes();
        let is_new = self.captures_seen.replace(changes) != changes;
        if is_new {
            self.is_changed.set(true);
        }
        is_new
    }

    /// Where pages are painted.
    pub fn area(&self) -> &PageArea {
        &self.area
    }

    pub fn views(&self) -> Vec<TabView> {
        let tabs = self.tabs.borrow();
        tabs.iter()
            .map(|tab| TabView {
                title: name(tab),
                icon: tab.icon.clone(),
                color: tab.color,
                group: self.group_of(tab),
                is_loading: tab.is_loading || tab.is_asking(),
                can_stop: tab.can_stop(),
                progress: tab.progress(),
                is_pinned: tab.is_pinned,
                is_captured: (tab.webview.as_ref())
                    .is_some_and(|page| sanderling_media::capture::is_captured(page.id())),
                // Its title does not show, so something has to say that it has changed.
                has_news: tab.is_pinned && tab.is_lively && tab.left_at.is_some(),
                is_capturing: tab.captures.running().next().is_some(),
            })
            .collect()
    }

    fn group_of(&self, tab: &Tab) -> Option<TabGroup> {
        let page = tab.webview.as_ref().map(WebView::id);
        let look = self.extensions.group_look(page, tab.id.0)?;
        Some(TabGroup {
            title: look.title,
            color: TabColor::named(look.color),
        })
    }

    /// The group that an extension has put a tab into.
    pub fn group_at(&self, index: usize) -> Option<TabGroup> {
        self.group_of(self.tabs.borrow().get(index)?)
    }

    pub fn leave_group(&self, index: usize) {
        let page = (self.tabs.borrow().get(index)).and_then(|tab| Some(tab.webview.as_ref()?.id()));
        if let Some(page) = page {
            self.extensions.ungroup(page);
        }
    }

    /// Shows the groups that tabs are in now.
    pub fn groups_changed(&self) {
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    /// The number of a page's tab, see [`TabId`].
    pub fn key(&self, page: WebViewId) -> Option<u64> {
        let index = self.index(page)?;
        Some(self.tabs.borrow()[index].id.0)
    }

    /// The number of the tab on the screen, if it only has the page for new tabs.
    pub fn empty_key(&self) -> Option<u64> {
        let tabs = self.tabs.borrow();
        let tab = tabs.get(self.active.get())?;
        (tab.webview.is_none() && tab.url.is_none()).then_some(tab.id.0)
    }

    pub fn screen(&self) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    pub fn index(&self, id: WebViewId) -> Option<usize> {
        let tabs = self.tabs.borrow();
        tabs.iter().position(|tab| {
            tab.webview
                .as_ref()
                .is_some_and(|webview| webview.id() == id)
        })
    }

    pub fn get(&self, id: WebViewId) -> Option<WebView> {
        let tabs = self.tabs.borrow();
        tabs[self.index(id)?].webview.clone()
    }

    pub fn has(&self, id: WebViewId) -> bool {
        self.index(id).is_some()
    }

    /// Whether the user has ever done something with this page or the ones before it in its tab. It
    /// says itself that it was clicked, and is not trusted.
    pub fn may_open_small_window(&self, id: WebViewId) -> bool {
        (self.index(id)).is_some_and(|index| self.tabs.borrow()[index].pressed_on.is_some())
    }

    /// The pages in these tabs, or in all, that the user has done something with.
    pub fn used_pages(&self, tabs: Option<&[TabId]>) -> Vec<WebView> {
        let is_wanted = |tab: &&Tab| {
            tab.pressed_on.is_some() && tabs.is_none_or(|wanted| wanted.contains(&tab.id))
        };
        let tabs = self.tabs.borrow();
        let tabs = tabs.iter().filter(is_wanted);
        tabs.filter_map(|tab| tab.webview.clone()).collect()
    }

    /// Empty for an unknown one.
    pub fn title_of(&self, id: WebViewId) -> String {
        let index = self.index(id);
        index.map(|index| self.tabs.borrow()[index].title.clone()).unwrap_or_default()
    }

    /// Whether the small window shows a film of this page.
    pub fn has_film_outside(&self, id: WebViewId) -> bool {
        (self.index(id)).is_some_and(|index| self.tabs.borrow()[index].has_film_outside)
    }

    pub fn set_film_outside(&self, id: WebViewId, is_outside: bool) {
        if let Some(index) = self.index(id) {
            self.tabs.borrow_mut()[index].has_film_outside = is_outside;
            self.is_changed.set(true);
            self.window.request_redraw();
        }
    }

    /// Whether the page shows a map that one can walk in.
    pub fn has_map(&self, page: &WebView) -> bool {
        sanderling::maps::IS_ON && page.url().is_some_and(|url| self.ad_blocker.maps.has_map(page.id(), &url))
    }

    /// Whether the active tab has a film for the small window, and whether one of it is there now.
    pub fn film(&self) -> Option<bool> {
        let tabs = self.tabs.borrow();
        let tab = tabs.get(self.active.get())?;
        (tab.has_film_outside || !tab.film_offers.is_empty()).then_some(tab.has_film_outside)
    }

    /// The address to show for the active tab: for a book, that of the page that it is from.
    pub fn shown_url(&self) -> Option<Url> {
        let url = self.url()?;
        Some(reader::source(&url).unwrap_or(url))
    }

    /// Whether the active tab shows a story as a book. None if it has none.
    pub fn reader(&self) -> Option<bool> {
        let tabs = self.tabs.borrow();
        let tab = tabs.get(self.active.get())?;
        let url = tab.url.as_ref()?;
        if reader::source(url).is_some() {
            return Some(true);
        }
        (tab.story_at.as_ref() == Some(url) && !tab.is_loading).then_some(false)
    }

    /// Whether going back once leads to this page.
    pub fn is_before(&self, page: &Url) -> bool {
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.get(self.active.get()) else {
            return false;
        };
        let (urls, current) = &tab.history;
        let without_part = |url: &Url| {
            let mut url = url.clone();
            url.set_fragment(None);
            url
        };
        let before = current.checked_sub(1).and_then(|before| urls.get(before));
        before.is_some_and(|before| without_part(before) == without_part(page))
    }

    /// Has the page put its newest film into the small window, or take it back.
    pub fn toggle_small_window(&self) {
        // The page may open it now.
        self.note_action();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            while let Some((_, offer)) = tab.film_offers.last() {
                if offer.send(()).is_ok() {
                    break;
                }
                // Its process is gone.
                tab.film_offers.pop();
            }
        }
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    pub fn webview(&self, id: WebViewId) -> Option<WebView> {
        let index = self.index(id)?;
        self.tabs.borrow()[index].webview.clone()
    }

    /// The addresses in the history of a page, and which of them it is at.
    pub fn history_of(&self, id: WebViewId) -> (Vec<Url>, usize) {
        let index = self.index(id);
        index.map(|index| self.tabs.borrow()[index].history.clone()).unwrap_or_default()
    }

    /// Keeps the memory of a page until it goes somewhere else.
    pub fn stay_awake(&self, id: WebViewId) {
        if let Some(index) = self.index(id) {
            self.tabs.borrow_mut()[index].must_stay = true;
        }
    }

    /// An extension answers what a page asks the person.
    pub fn answer_dialog(&self, page: WebViewId, accepts: bool, text: Option<String>) {
        self.dialog_answers.borrow_mut().push((page, accepts, text));
        self.window.request_redraw();
    }

    /// Who a page's messages are from.
    pub fn site(&self, id: WebViewId) -> String {
        let tabs = self.tabs.borrow();
        let url = self.index(id).and_then(|index| tabs[index].url.as_ref());
        match url.and_then(Url::host_str) {
            Some(host) => host.to_owned(),
            None => "This page".into(),
        }
    }

    /// Changes what is known about a page's tab.
    fn update(&self, webview: &WebView, change: impl FnOnce(&mut Tab)) {
        if let Some(index) = self.index(webview.id()) {
            change(&mut self.tabs.borrow_mut()[index]);
            self.is_changed.set(true);
        }
    }

    // Opening and closing

    /// Opens a tab after the others, or a tab with nothing in it. Not to be called while Servo is
    /// running a delegate.
    pub fn open(&self, url: Option<Url>, activate: bool) -> Option<WebView> {
        if let Some(tab) = url.as_ref().and_then(|url| self.ready_tab(url)) {
            let webview = tab.webview.clone();
            self.add(self.count(), tab, activate);
            webview.iter().for_each(|webview| self.tell_of_ready(webview));
            return webview;
        }
        self.open_new(url, activate)
    }

    /// The same, but always loads the page.
    pub fn open_new(&self, url: Option<Url>, activate: bool) -> Option<WebView> {
        if let Some(url) = url.as_ref().filter(|url| servo::leads_outside(url)) {
            // There is nothing to show in a tab.
            self.ask_about_app(url.clone());
            return None;
        }
        let page = url.clone().or_else(|| self.extensions.new_tab_page());
        let tab = Tab {
            webview: page.map(|page| self.new_page(page)),
            is_loading: url.is_some(),
            url,
            ..Tab::default()
        };
        let webview = tab.webview.clone();
        self.add(self.count(), tab, activate);
        webview
    }

    /// Opens a page for a service worker of this origin, so that the site there knows that it was not
    /// the user who typed the address.
    pub fn open_for_worker(&self, url: Url, origin: ImmutableOrigin) -> WebView {
        let builder = WebViewBuilder::new(&self.servo, self.area.clone());
        let builder = self.prepare(builder).url(url.clone()).opened_by(origin);
        let webview = self.like_others(builder.build());
        let tab = Tab {
            webview: Some(webview.clone()),
            is_loading: true,
            url: Some(url),
            ..Tab::default()
        };
        self.add(self.count(), tab, true);
        webview
    }

    /// The address and the title of every tab.
    pub fn addresses(&self) -> Vec<(Option<Url>, String)> {
        let tabs = self.tabs.borrow();
        tabs.iter()
            .map(|tab| (tab.url.clone(), name(tab)))
            .collect()
    }

    /// Opens a tab after the others whose page loads only once the tab is chosen.
    pub fn open_later(&self, tab: SavedTab) -> TabId {
        let tab = Tab {
            url: Some(tab.url),
            title: tab.title,
            color: tab.color.and_then(TabColor::known),
            is_pinned: tab.is_pinned,
            is_waiting: true,
            ..Tab::default()
        };
        self.add(self.count(), tab, false)
    }

    /// Puts a tab as close to a place as it can be. See `allowed_place`.
    fn add(&self, index: usize, tab: Tab, activate: bool) -> TabId {
        let index = self.allowed_place(tab.is_pinned, index);
        let is_first = self.count() == 0;
        if let Some(webview) = &tab.webview
            && !activate
            && !is_first
        {
            // It starts out on top of the others. One that is chosen now is not hidden before, as
            // the page would hear of it.
            webview.hide();
        }
        let mut tab = tab;
        tab.left_at = Some(Instant::now());
        self.last_id.set(self.last_id.get() + 1);
        let id = TabId(self.last_id.get());
        tab.id = id;
        self.tabs.borrow_mut().insert(index, tab);
        if index <= self.active.get() && !is_first {
            self.active.set(self.active.get() + 1);
        }
        if activate || is_first {
            self.activate(index);
        }
        self.is_changed.set(true);
        id
    }

    /// Prepares a page with everything but its address.
    fn prepare(&self, builder: WebViewBuilder) -> WebViewBuilder {
        let mut builder = builder.hidpi_scale_factor(Scale::new(self.window.page_scale() as f32));
        if let Some(this) = self.this.upgrade() {
            builder = builder.delegate(this);
        }
        builder = builder.geolocation_delegate(locating::delegate());
        builder.user_content_manager(self.content.clone())
    }

    /// Lets Servo prepare what every page needs for drawing, also while all tabs are empty. Does
    /// nothing if that has been done since the last page went.
    pub fn get_ready_to_draw(&self) {
        self.servo.prepare_rendering_context(self.area.clone());
    }

    /// The other way round, for when the window goes.
    pub fn stop_drawing(&self) {
        self.servo.forget_rendering_context(self.area.clone());
    }

    fn new_page(&self, url: Url) -> WebView {
        self.new_page_for(url, None)
    }

    /// A page that something else than this looks after, if it is for that.
    fn new_page_for(&self, url: Url, other: Option<Rc<dyn WebViewDelegate>>) -> WebView {
        self.new_page_with(url, |builder| match other {
            Some(other) => builder.delegate(other),
            None => builder,
        })
    }

    fn new_page_with(
        &self,
        url: Url,
        change: impl FnOnce(WebViewBuilder) -> WebViewBuilder,
    ) -> WebView {
        let builder = WebViewBuilder::new(&self.servo, self.area.clone());
        self.like_others(change(self.prepare(builder).url(url)).build())
    }

    /// Makes a new page look like the others.
    fn like_others(&self, webview: WebView) -> WebView {
        webview.notify_theme_change(self.theme.get());
        // The window may have changed size while no page was there to be told.
        webview.resize(self.page_size());
        webview.set_page_zoom(self.zoom.get());
        webview
    }

    /// The user has clicked a link in the active page.
    pub fn note_click(&self, link: &Url) {
        let mut tabs = self.tabs.borrow_mut();
        let Some(tab) = tabs.get_mut(self.active.get()) else {
            return;
        };
        let is_on_page = tab.url.as_ref().is_some_and(|url| {
            url[..url::Position::AfterQuery] == link[..url::Position::AfterQuery]
        });
        if !is_on_page && matches!(link.scheme(), "http" | "https") {
            tab.asking_until = Some(Instant::now() + CLICK_LIMIT);
            self.is_changed.set(true);
            self.window.request_redraw();
        }
    }

    /// Goes to an address in the active tab.
    pub fn load(&self, url: Url) {
        if servo::leads_outside(&url) {
            return self.ask_about_app(url);
        }
        let index = self.active.get();
        // Not over a page that the user may want to go back to.
        let has_page = (self.tabs.borrow().get(index)).is_none_or(|tab| tab.has_page);
        if !has_page && let Some(ready) = self.ready_tab(&url) {
            return self.fill(index, ready);
        }
        // The engine cannot go elsewhere before the first page has come, and that can take long.
        let unfinished = match self.tabs.borrow_mut().get_mut(index) {
            Some(tab) if !tab.has_page => tab.webview.take(),
            _ => None,
        };
        if let Some(webview) = unfinished {
            self.leave(webview);
        }
        let webview = self.page();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(index) {
            tab.url = Some(url.clone());
            tab.title.clear();
            tab.icon = None;
            tab.is_loading = true;
            tab.no_sandbox = None;
            tab.crash = None;
            tab.is_waiting = false;
            tab.sleep = Sleep::Awake;
            tab.scrolled_to = None;
            tab.films = None;
            tab.must_stay = false;
            tab.arrived_at = None;
            tab.noted = None;
            // The user goes there, and not the page that opened the tab.
            tab.opener = None;
            tab.has_led_to_app = false;
            tab.captures = Captures::default();
        }
        match webview {
            Some(webview) => webview.load(url),
            None => {
                let webview = self.new_page(url);
                if let Some(tab) = self.tabs.borrow_mut().get_mut(index) {
                    tab.webview = Some(webview);
                }
                self.is_switched.set(true);
            }
        }
        self.is_changed.set(true);
    }

    pub fn reload(&self) {
        match (self.page(), self.url()) {
            (Some(webview), _) => webview.reload(),
            // The page has crashed.
            (None, Some(url)) => self.load(url),
            (None, None) => {}
        }
    }

    /// Whether the active tab waits for something that [`Self::stop`] ends.
    pub fn can_stop(&self) -> bool {
        let tabs = self.tabs.borrow();
        let active = tabs.get(self.active.get());
        active.is_some_and(Tab::can_stop)
    }

    /// Stops loading in the active tab. The page that is there stays, with what it has.
    pub fn stop(&self) {
        let unfinished = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(self.active.get()) else {
                return;
            };
            tab.is_loading = false;
            tab.is_leaving = false;
            tab.has_head = false;
            tab.asking_until = None;
            match &tab.webview {
                Some(webview) if tab.has_page => {
                    webview.stop_loading();
                    let url = webview.url().filter(|url| url.as_str() != ASLEEP);
                    if url.is_some() && url != tab.url {
                        tab.url = url;
                        tab.title = webview.page_title().unwrap_or_default();
                    }
                    None
                }
                // Nothing has come yet. The address stays, and loading again starts anew.
                _ => tab.webview.take(),
            }
        };
        if let Some(webview) = unfinished {
            self.leave(webview);
            self.is_switched.set(true);
        }
        self.is_changed.set(true);
    }

    pub fn activate(&self, index: usize) {
        if index >= self.count() {
            return;
        }
        let before = self.page();
        let now = Instant::now();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            tab.left_at = Some(now);
            tab.is_lively = false;
        }
        self.active.set(index);
        if let Some(tab) = self.tabs.borrow_mut().get_mut(index) {
            tab.left_at = None;
        }
        if self.cycle.borrow().is_none() {
            self.note_active();
        }
        self.release_soon();
        self.wake(index);
        let now = self.page();
        if let Some(before) = before
            && now.as_ref().map(WebView::id) != Some(before.id())
        {
            before.notify_input_event(servo::InputEvent::MouseLeftViewport(
                MouseLeftViewportEvent::default(),
            ));
            before.set_focused(false);
            before.hide();
        }
        if let Some(now) = now {
            now.show();
        }
        self.is_changed.set(true);
        self.is_switched.set(true);
        let waiting = self.tabs.borrow().get(index).and_then(|tab| {
            let url = tab.url.clone().filter(|_| tab.is_waiting)?;
            Some((url, tab.title.clone()))
        });
        if let Some((url, title)) = waiting {
            self.load(url);
            // Until the page has its own.
            if let Some(tab) = self.tabs.borrow_mut().get_mut(index)
                && tab.title.is_empty()
            {
                tab.title = title;
            }
        }
    }

    /// Brings the page of a sleeping tab back.
    fn wake(&self, index: usize) {
        let webview = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(index) else {
                return;
            };
            match tab.sleep {
                Sleep::Awake | Sleep::Waking { .. } => return,
                Sleep::Asked => {
                    tab.sleep = Sleep::Awake;
                    return;
                }
                // Once it is asleep.
                Sleep::Falling => None,
                Sleep::Asleep => {
                    tab.sleep = Sleep::Waking { has_begun: false };
                    tab.webview.clone()
                }
            }
        };
        if let Some(webview) = webview {
            webview.go_back(1);
        }
    }

    /// Asks the pages of tabs that nobody has looked at for a while whether they can sleep, and
    /// gives memory back. Returns when to come again.
    pub fn tick(&self) -> Option<Instant> {
        let now = Instant::now();
        let mut next = None;
        let mut at = |time: Instant| next = Some(next.map_or(time, |next: Instant| next.min(time)));
        if let Some(since) = self.filled_since.get() {
            if since + full_screen_note::SHOWN_FOR > now {
                at(since + full_screen_note::SHOWN_FOR);
            } else {
                self.filled_since.set(None);
                self.window.request_redraw();
            }
        }
        let mut arrived = Vec::new();
        for tab in self.tabs.borrow_mut().iter_mut() {
            let Some(arrived_at) = tab.arrived_at else {
                continue;
            };
            if arrived_at + VISIT_AFTER > now {
                at(arrived_at + VISIT_AFTER);
            } else {
                tab.arrived_at = None;
                arrived.extend(tab.webview.clone());
            }
        }
        for webview in arrived {
            self.look(&webview);
        }
        if let Some(sleep_after) = self.sleep_after.get() {
            let is_short = servo_allocator::is_memory_short();
            let mut tired = Vec::new();
            for tab in self.tabs.borrow_mut().iter_mut() {
                let (Some(left_at), Some(webview)) = (tab.left_at, &tab.webview) else {
                    continue;
                };
                if !tab.can_sleep() {
                    continue;
                }
                let (sleeps_at, look_at) = bedtime(left_at, sleep_after, is_short, now);
                if sleeps_at > now {
                    at(sleeps_at.min(look_at));
                    continue;
                }
                if self.servo.is_in_call(webview.id()) {
                    // As if the user had only left it now, like a tab that can be heard.
                    tab.left_at = Some(now);
                    at(now + sleep_after);
                    continue;
                }
                tab.sleep = Sleep::Asked;
                tired.push((webview.clone(), tab.was_pressed()));
            }
            for (webview, was_pressed) in tired {
                self.ask_to_sleep(&webview, was_pressed, |_| {});
            }
        }
        if let Some(time) = self.look_ahead(now) {
            at(time);
        }
        if let Some(time) = self.look_for_next_page(now) {
            at(time);
        }
        for tab in self.tabs.borrow_mut().iter_mut() {
            match tab.asking_until {
                Some(asking_until) if asking_until > now => at(asking_until),
                Some(_) => {
                    tab.asking_until = None;
                    self.is_changed.set(true);
                    self.window.request_redraw();
                }
                None => {}
            }
        }
        if let Some(release_at) = self.release_at.get() {
            let release_at = release_at.max(self.used_at.get() + CALM);
            if release_at > now {
                at(release_at);
            } else if self.is_loading() && now < release_at + RELEASE_LIMIT {
                at(now + CALM);
            } else {
                self.release_at.set(None);
                self.servo.release_memory();
                servo_allocator::release_memory();
            }
        }
        if let Some(drew_at) = self.drew_at.get() {
            let rests_at = drew_at + REST_AFTER;
            if rests_at > now {
                at(rests_at);
            } else {
                self.drew_at.set(None);
                self.rested_at.set(Some(now));
                self.servo.release_render_targets();
            }
        }
        if let Some(mut report_at) = self.report_at.get() {
            if report_at <= now {
                memory::report(&self.servo);
                report_at = now + memory::REPORT_EVERY;
                self.report_at.set(Some(report_at));
            }
            at(report_at);
        }
        if let Some(time) = memory::set_aside_when_idle(now) {
            at(time);
        }
        next
    }

    /// Notes that the user has typed or chosen where the active tab goes, or the last one.
    pub fn note_choice(&self, is_last: bool) {
        let mut tabs = self.tabs.borrow_mut();
        let index = if is_last {
            tabs.len().saturating_sub(1)
        } else {
            self.active.get()
        };
        if let Some(tab) = tabs.get_mut(index) {
            tab.is_chosen = true;
        }
    }

    /// Asks a page about itself, for the user's history.
    fn look(&self, webview: &WebView) {
        let this = self.this.clone();
        let id = webview.id();
        webview.evaluate_javascript(ABOUT, move |answer| {
            if let (Some(this), Ok(JSValue::Array(answer))) = (this.upgrade(), answer) {
                this.looked(id, &answer);
            }
        });
    }

    fn looked(&self, id: WebViewId, answer: &[JSValue]) {
        let [
            JSValue::String(address),
            JSValue::Boolean(false),
            JSValue::String(title),
            JSValue::String(about),
            JSValue::Boolean(has_story),
        ] = answer
        else {
            return;
        };
        let Some(index) = self.index(id) else { return };
        let tab = &mut self.tabs.borrow_mut()[index];
        // It can have gone on in the meantime.
        let Some(url) = tab.url.clone().filter(|url| url.as_str() == address) else {
            return;
        };
        tab.story_at = has_story.then(|| url.clone());
        let (title, about) = (title.trim().to_owned(), about.clone());
        let is_noted = (tab.noted.as_ref()).is_some_and(|(noted, _)| *noted == url);
        let seen = if is_noted {
            Seen::Describe { url, title, about }
        } else {
            tab.arrived_at = None;
            tab.noted = Some((url.clone(), Instant::now()));
            Seen::Visit {
                url,
                title,
                about,
                is_typed: std::mem::take(&mut tab.is_chosen),
            }
        };
        self.seen.borrow_mut().push(seen);
        self.is_changed.set(true);
    }

    pub fn note_use(&self) {
        self.used_at.set(Instant::now());
        memory::note_use();
    }

    /// Whether the active tab is loading a page.
    fn is_loading(&self) -> bool {
        (self.tabs.borrow().get(self.active.get())).is_some_and(|tab| tab.is_loading)
    }

    /// Gives memory back once the user pauses.
    pub fn release_soon(&self) {
        self.release_at.set(Some(Instant::now() + RELEASE_AFTER));
    }

    /// Lets a tab sleep now, if nothing keeps it awake. `done` learns whether it does.
    pub fn put_to_sleep(&self, index: usize, done: impl FnOnce(bool) + 'static) {
        let tired = self.tabs.borrow_mut().get_mut(index).and_then(|tab| {
            let webview = tab.webview.clone().filter(|_| tab.can_sleep())?;
            if self.servo.is_in_call(webview.id()) {
                return None;
            }
            tab.sleep = Sleep::Asked;
            Some((webview, tab.was_pressed()))
        });
        match tired {
            Some((webview, was_pressed)) => self.ask_to_sleep(&webview, was_pressed, done),
            None => done(false),
        }
    }

    /// Its tab has to be `Asked`.
    fn ask_to_sleep(&self, webview: &WebView, was_pressed: bool, done: impl FnOnce(bool) + 'static) {
        let may_sleep = MAY_SLEEP.replace("PLACES", film_places::PLACES);
        let this = self.this.clone();
        let id = webview.id();
        webview.evaluate_javascript(format!("{may_sleep}({was_pressed})"), move |answer| {
            done(this.upgrade().is_some_and(|this| this.sleep(id, answer.ok())));
        });
    }

    /// Returns whether the tab sleeps.
    fn sleep(&self, id: WebViewId, answer: Option<JSValue>) -> bool {
        let is_heard = answer == Some(JSValue::String("later".into()));
        let (scrolled_to, films) = match answer {
            Some(JSValue::Array(place)) => match &place[..] {
                [JSValue::Number(x), JSValue::Number(y), JSValue::String(films)] => {
                    (Some((*x, *y)), Some(films.clone()))
                }
                _ => (None, None),
            },
            _ => (None, None),
        };
        let Some(index) = self.index(id) else {
            return false;
        };
        let webview = {
            let tab = &mut self.tabs.borrow_mut()[index];
            if tab.sleep != Sleep::Asked {
                // It has been chosen or gone elsewhere in the meantime.
                return false;
            }
            if is_heard {
                // As if the user had only left it now.
                tab.sleep = Sleep::Awake;
                tab.left_at = Some(Instant::now());
                return false;
            }
            if scrolled_to.is_none() {
                tab.sleep = Sleep::Awake;
                tab.must_stay = true;
                return false;
            }
            tab.sleep = Sleep::Falling;
            tab.scrolled_to = scrolled_to;
            tab.films = tab.url.clone().zip(films);
            tab.webview.clone()
        };
        if let (Some(webview), Ok(url)) = (webview, Url::parse(ASLEEP)) {
            webview.load(url);
        }
        true
    }

    /// Notes that the user has typed something into the active page.
    pub fn note_typing(&self) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            tab.must_stay = true;
        }
    }

    /// How many steps back or forward the next page is, over the places where the tab slept.
    pub fn steps(&self, forward: bool) -> Option<usize> {
        let tabs = self.tabs.borrow();
        let (urls, current) = &tabs.get(self.active.get())?.history;
        let is_page = |url: &Url| url.as_str() != ASLEEP;
        let skipped = if forward {
            urls.iter().skip(current + 1).position(is_page)
        } else {
            urls.iter().take(*current).rev().position(is_page)
        };
        skipped.map(|skipped| skipped + 1)
    }

    /// Goes to a neighbour, around the ends.
    pub fn step(&self, forward: bool) {
        let count = self.count();
        let step = if forward { 1 } else { count.saturating_sub(1) };
        if count > 0 {
            self.activate((self.active.get() + step) % count);
        }
    }

    /// Goes to the tab that was used last, and to those before it while Ctrl stays down.
    pub fn cycle(&self, forward: bool) {
        let active = self.id_at(self.active.get());
        let is_going_on = (self.cycle.borrow().as_ref())
            .is_some_and(|(order, place)| order.get(*place).copied() == active);
        if !is_going_on {
            self.stop_cycling();
            *self.cycle.borrow_mut() = Some((self.by_use(), 0));
        }
        let next = {
            let mut cycle = self.cycle.borrow_mut();
            let Some((order, place)) = cycle.as_mut() else {
                return;
            };
            let step = if forward { 1 } else { order.len() - 1 };
            // One of them can have closed by itself.
            let next = (0..order.len()).find_map(|_| {
                *place = (*place + step) % order.len();
                self.index_of(order[*place])
            });
            next
        };
        if let Some(next) = next {
            self.activate(next);
        }
    }

    /// Call this when Ctrl is let go of. The tab that shows is the last used one from now on.
    pub fn stop_cycling(&self) {
        if self.cycle.take().is_some() {
            self.note_active();
        }
    }

    fn note_active(&self) {
        let Some(active) = self.id_at(self.active.get()) else {
            return;
        };
        let mut recent = self.recent.borrow_mut();
        recent.retain(|id| *id != active && self.index_of(*id).is_some());
        recent.insert(0, active);
    }

    /// All tabs, the last used first, and those that nobody has looked at yet at the end.
    fn by_use(&self) -> Vec<TabId> {
        let mut order = self.recent.borrow().clone();
        order.retain(|id| self.index_of(*id).is_some());
        for tab in self.tabs.borrow().iter() {
            if !order.contains(&tab.id) {
                order.push(tab.id);
            }
        }
        order
    }

    /// Closing the last tab closes the window.
    pub fn close(&self, index: usize) {
        if index >= self.count() {
            return;
        }
        let mut tab = self.tabs.borrow_mut().remove(index);
        self.leave_neighbours(&mut tab);
        if let Some(url) = tab.url {
            let mut closed = self.closed.borrow_mut();
            if closed.len() == CLOSED_LIMIT {
                closed.remove(0);
            }
            let tab = SavedTab {
                url,
                // The page has its own again soon.
                title: String::new(),
                color: tab.color,
                is_pinned: tab.is_pinned,
            };
            closed.push((tab, Instant::now()));
        }
        match tab.webview {
            Some(webview) => self.leave(webview),
            None => self.extensions.empty_closed(tab.id.0),
        }
        let active = self.active.get();
        if index < active {
            self.active.set(active - 1);
        } else if index == active && self.count() > 0 {
            self.activate(active.min(self.count() - 1));
        }
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    /// What a page was going to turned out to be a file. The page stays, if there is one.
    pub fn download_started(&self, webview: WebViewId) {
        let Some(index) = self.index(webview) else {
            return;
        };
        let mut tabs = self.tabs.borrow_mut();
        let count = tabs.len();
        let tab = &mut tabs[index];
        tab.is_loading = false;
        tab.is_leaving = false;
        tab.asking_until = None;
        self.is_changed.set(true);
        if tab.has_page {
            if let Some(webview) = &tab.webview {
                tab.url = webview.url();
                tab.title = webview.page_title().unwrap_or_default();
            }
            return;
        }
        // Reopening it would only start the download again.
        tab.url = None;
        if tab.is_from_link && count > 1 {
            drop(tabs);
            if index == self.active.get() && index > 0 {
                // Back to where the link most likely was.
                self.activate(index - 1);
            }
            return self.close(index);
        }
        let empty = Tab {
            color: tab.color,
            is_pinned: tab.is_pinned,
            ..Tab::default()
        };
        let tab = std::mem::replace(tab, empty);
        drop(tabs);
        if let Some(webview) = tab.webview {
            self.leave(webview);
        }
        if index == self.active.get() {
            self.is_switched.set(true);
        }
    }

    pub fn colors(&self) -> Vec<Option<TabColor>> {
        self.tabs.borrow().iter().map(|tab| tab.color).collect()
    }

    pub fn set_color(&self, index: usize, color: Option<TabColor>) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(index) {
            tab.color = color.and_then(TabColor::known);
            self.is_changed.set(true);
            self.window.request_redraw();
        }
    }

    /// Gives a tab the next colour, or none after the last.
    pub fn change_color(&self, index: usize) {
        let color = self.colors().get(index).copied().flatten();
        self.set_color(index, TabColor::after(color));
    }

    /// Puts a tab in another place. Pinned tabs stay among each other, and so do the rest.
    pub fn move_tab(&self, from: usize, to: usize) {
        let count = self.count();
        if from >= count || to >= count {
            return;
        }
        let pinned = self.pinned_count();
        let to = if from < pinned {
            to.min(pinned - 1)
        } else {
            to.max(pinned)
        };
        if to != from {
            self.put(from, to, from < pinned);
        }
    }

    fn put(&self, from: usize, to: usize, is_pinned: bool) {
        let active = self.id_at(self.active.get());
        {
            let mut tabs = self.tabs.borrow_mut();
            let mut tab = tabs.remove(from);
            tab.is_pinned = is_pinned;
            tabs.insert(to, tab);
        }
        if let Some(active) = active.and_then(|active| self.index_of(active)) {
            self.active.set(active);
        }
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    /// How many tabs are pinned. They are the first ones.
    pub fn pinned_count(&self) -> usize {
        let tabs = self.tabs.borrow();
        tabs.iter().take_while(|tab| tab.is_pinned).count()
    }

    pub fn is_pinned(&self, index: usize) -> bool {
        index < self.pinned_count()
    }

    /// The closest place to `index` where a tab that is not here yet can go.
    pub fn allowed_place(&self, is_pinned: bool, index: usize) -> usize {
        let pinned = self.pinned_count();
        if is_pinned {
            index.min(pinned)
        } else {
            index.clamp(pinned, self.count())
        }
    }

    /// Pins a tab, after the others that are, or makes it the first of the ordinary ones.
    pub fn set_pinned(&self, index: usize, is_pinned: bool) {
        if index >= self.count() || self.is_pinned(index) == is_pinned {
            return;
        }
        let pinned = self.pinned_count();
        let to = if is_pinned { pinned } else { pinned - 1 };
        self.put(index, to, is_pinned);
        let webview = self.tabs.borrow()[to].webview.clone();
        if let Some(webview) = webview {
            self.extensions.tab_pinned(&webview, is_pinned);
        }
    }

    /// The hosts of pinned tabs whose pages have not loaded yet, and that have no icon.
    pub fn pinned_without_icon(&self) -> Vec<String> {
        let tabs = self.tabs.borrow();
        let tabs = tabs.iter().filter(|tab| tab.is_pinned && lacks_icon(tab));
        tabs.filter_map(|tab| Some(history::host(tab.url.as_ref()?.as_str())?.to_owned()))
            .collect()
    }

    /// Gives pinned tabs the icon of their host, until their pages load and have their own.
    pub fn set_pinned_icon(&self, host: &str, icon: &Arc<Pixmap>) {
        for tab in self.tabs.borrow_mut().iter_mut() {
            let url = tab.url.as_ref().map(Url::as_str);
            if tab.is_pinned && lacks_icon(tab) && url.and_then(history::host) == Some(host) {
                tab.icon = Some(icon.clone());
                self.is_changed.set(true);
            }
        }
    }

    /// When the last of the closed tabs that can come back was closed.
    pub fn last_closed(&self) -> Option<Instant> {
        self.closed.borrow().last().map(|(_, at)| *at)
    }

    pub fn reopen(&self) {
        let closed = self.closed.borrow_mut().pop();
        if let Some((tab, _)) = closed {
            self.open(Some(tab.url), true);
            self.set_color(self.active.get(), tab.color);
            // It is after all the others.
            self.set_pinned(self.active.get(), tab.is_pinned);
        }
    }

    fn leave(&self, webview: WebView) {
        capture::forget_watchers(webview.id());
        making::forget(webview.id());
        self.extensions.tab_closed(webview.id());
        self.inspector.tab_closed(webview.id());
        webview.hide();
        self.leaving.borrow_mut().push(webview);
        self.release_soon();
    }

    /// Lets go of closed pages. Not to be called while Servo is running a delegate.
    pub fn clean_up(&self) {
        let leaving = self.leaving.take();
        drop(leaving);
    }

    /// Tells extensions that all tabs close, when their window does and others stay.
    pub fn tell_closing(&self) {
        for webview in self.webviews() {
            self.extensions.tab_closed(webview.id());
        }
    }

    /// The person did not want the page's passkey, or it went wrong. It takes another click or key
    /// before the site can ask again: the window of Windows is in the way of closing the tab.
    pub fn passkey_refused(&self, page: WebViewId) {
        if let Some(index) = self.index(page) {
            self.tabs.borrow_mut()[index].pressed_on = None;
        }
    }

    /// Whether the person has used this site in the tab. It may have gone to another of its pages
    /// since then, as many do between the name and the password.
    pub fn may_ask_for_passkey(&self, page: WebViewId, origin: &str) -> bool {
        let Some(index) = self.index(page) else {
            return false;
        };
        let tabs = self.tabs.borrow();
        let pressed_on = tabs[index].pressed_on.as_ref();
        Url::parse(origin)
            .is_ok_and(|asks| pressed_on.is_some_and(|pressed_on| is_same_site(pressed_on, &asks)))
    }

    /// Opens a page from the side panel of an extension, next to the active tab.
    pub fn open_from_panel(&self, request: CreateNewWebViewRequest) {
        if request.url.as_ref().is_some_and(settings_page::is_own) {
            return;
        }
        let url = request.url.clone();
        let url = url.or_else(|| Url::parse("about:blank").ok());
        let webview = self.prepare(request.builder(self.area.clone())).build();
        webview.notify_theme_change(self.theme.get());
        webview.set_page_zoom(self.zoom.get());
        let tab = Tab {
            webview: Some(webview),
            url,
            is_from_link: true,
            must_stay: true,
            ..Tab::default()
        };
        self.add(self.active.get() + 1, tab, true);
    }

    /// Closes everything, so that Servo can shut down.
    pub fn close_all(&self) {
        self.controls.take();
        self.sign_in_requests.take();
        self.passkey_news.take();
        self.capture_requests.take();
        self.permission_wishes.take();
        self.tabs.take();
        drop(self.next_page.get().and_then(NextPage::end));
        if let Some(ahead) = self.ahead.get().filter(|ahead| ahead.is_of(&self.window)) {
            // It draws on this window.
            drop(ahead.end());
        }
        self.clean_up();
    }

    // The window

    /// The height of the strip on the screen.
    pub fn strip_height(&self) -> u32 {
        if self.is_fullscreen.get() {
            0
        } else {
            let bookmarks = if self.shows_bookmarks.get() {
                strip::BOOKMARKS_HEIGHT
            } else {
                0.0
            };
            let sign = if self.shows_capture.get() {
                capture_sign::HEIGHT
            } else {
                0.0
            };
            let height = strip::height(self.side.get().is_none()) + bookmarks + sign;
            (height * self.window.scale_factor()).round() as u32
        }
    }

    /// The bottom of the address bar on the screen, where the lists of its buttons start.
    pub fn toolbar_height(&self) -> u32 {
        let toolbar = strip::height(self.side.get().is_none()) * self.window.scale_factor();
        let toolbar = toolbar.round() as u32;
        toolbar.min(self.strip_height())
    }

    /// The width of the list of tabs at the side on the screen.
    pub fn side_width(&self) -> u32 {
        match self.side.get() {
            Some(width) if !self.is_fullscreen.get() => {
                (width * self.window.scale_factor()).round() as u32
            }
            _ => 0,
        }
    }

    /// The width of the side panel on the screen. A good part of the window stays for the page.
    pub fn panel_width(&self) -> u32 {
        match self.panel.get() {
            Some(width) if !self.is_fullscreen.get() => {
                let window = self.window.inner_size().width.saturating_sub(self.side_width());
                let most = f64::from(window) * 0.6;
                (width * self.window.scale_factor()).min(most).round() as u32
            }
            _ => 0,
        }
    }

    pub fn devtools_width(&self) -> u32 {
        if !self.devtools_open.get() || self.is_fullscreen.get() {
            return 0;
        }
        let taken = self.side_width() + self.panel_width();
        let available = self.window.inner_size().width.saturating_sub(taken);
        let scale = self.window.scale_factor();
        let available_here = f64::from(available) / scale;
        let width = match self.devtools_wanted.get() {
            // Some of the page stays.
            Some(wanted) => wanted.min(available_here - 160.).max(320.),
            None => (available_here * 0.42).clamp(320., 640.),
        };
        ((width * scale).round() as u32).min(available.saturating_sub(1))
    }

    fn page_size(&self) -> PhysicalSize<u32> {
        let window = self.window.inner_size();
        PhysicalSize::new(
            window.width.saturating_sub(self.side_width() + self.panel_width() + self.devtools_width()).max(1),
            window.height.saturating_sub(self.strip_height()).max(1),
        )
    }

    /// What of the window shows the page.
    #[cfg(windows)]
    pub fn page_rect(&self) -> (PhysicalPosition<u32>, PhysicalSize<u32>) {
        let corner = PhysicalPosition::new(self.side_width(), self.strip_height());
        (corner, self.page_size())
    }

    /// Call this when the window or the strip has another size.
    pub fn resize(&self) {
        let window = self.window.inner_size();
        if window.width == 0 || window.height == 0 {
            // It is minimized.
            return;
        }
        if self.area.window.size() != window && self.area.window.make_current().is_ok() {
            self.area.window.resize(window);
        }
        self.area.left.set(self.side_width());
        // They share what they draw on, so telling one is enough.
        let webview = self
            .tabs
            .borrow()
            .iter()
            .find_map(|tab| tab.webview.clone());
        if let Some(webview) = webview {
            webview.resize(self.page_size());
        }
        self.is_changed.set(true);
    }

    pub fn set_scale(&self, scale: f64) {
        for webview in self.webviews() {
            webview.set_hidpi_scale_factor(Scale::new(scale as f32));
        }
        self.is_changed.set(true);
    }

    pub fn set_theme(&self, theme: Theme) {
        self.theme.set(theme);
        for webview in self.webviews() {
            webview.notify_theme_change(theme);
        }
        self.is_changed.set(true);
    }

    fn webviews(&self) -> Vec<WebView> {
        let tabs = self.tabs.borrow();
        tabs.iter().filter_map(|tab| tab.webview.clone()).collect()
    }

    /// The point on the page for one on the window.
    pub fn on_page(&self, window: DevicePoint) -> DevicePoint {
        DevicePoint::new(
            window.x - self.side_width() as f32,
            window.y - self.strip_height() as f32,
        )
    }

    fn sleep_of(&self, webview: &WebView) -> Sleep {
        let tabs = self.tabs.borrow();
        self.index(webview.id())
            .map_or(Sleep::Awake, |index| tabs[index].sleep)
    }

    /// Follows a tab as it falls asleep and wakes. Returns whether there is nothing else to do.
    fn has_slept(&self, webview: &WebView, status: LoadStatus) -> bool {
        let is_done = matches!(status, LoadStatus::Complete | LoadStatus::Stopped);
        let is_empty = webview.url().is_some_and(|url| url.as_str() == ASLEEP);
        match self.sleep_of(webview) {
            Sleep::Awake | Sleep::Asked if is_empty && is_done => {
                // A script has gone forward to where the tab slept.
                webview.go_back(1);
                true
            }
            Sleep::Awake | Sleep::Asked => false,
            Sleep::Falling => {
                if is_empty && is_done {
                    self.update(webview, |tab| tab.sleep = Sleep::Asleep);
                    self.release_soon();
                    if self.is_active(webview) {
                        self.wake(self.active.get());
                    }
                }
                true
            }
            Sleep::Asleep => true,
            Sleep::Waking { .. } => {
                if is_empty {
                    // This can be about the page already.
                    if status == LoadStatus::Started {
                        self.update(webview, |tab| {
                            tab.sleep = Sleep::Waking { has_begun: true };
                        });
                    }
                    return true;
                }
                if is_done {
                    let mut place = None;
                    let mut films = None;
                    let url = webview.url();
                    self.update(webview, |tab| {
                        tab.sleep = Sleep::Awake;
                        place = tab.scrolled_to.take();
                        // The address can lead to another site by now, which must not learn of them.
                        films = (tab.films.take()).filter(|(before, _)| {
                            url.is_some_and(|url| url.origin() == before.origin())
                        });
                    });
                    if let Some(script) = films.and_then(|(_, films)| film_places::put_back(&films)) {
                        webview.evaluate_javascript(script, |_| {});
                    }
                    if let Some((x, y)) = place {
                        let script = format!("scrollY || scrollTo({x}, {y})");
                        webview.evaluate_javascript(script, |_| {});
                    }
                }
                false
            }
        }
    }

    fn is_active(&self, webview: &WebView) -> bool {
        self.page().is_some_and(|page| page.id() == webview.id())
    }
}

impl WebViewDelegate for Tabs {
    fn check_spelling(
        &self,
        _: WebView,
        words: Vec<String>,
        answer: GenericCallback<SpellingAnswer>,
    ) {
        spelling::check(words, answer);
    }

    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    fn notify_new_frame_ready(&self, _: WebView) {
        memory::note_picture();
        // The picture that giving back memory causes is not a reason to do it again.
        let now = Instant::now();
        if (self.rested_at.get()).is_none_or(|rested_at| rested_at + SETTLING < now) {
            self.drew_at.set(Some(now));
        }
        self.is_frame_ready.set(true);
        self.window.request_redraw();
    }

    fn notify_url_changed(&self, webview: WebView, url: Url) {
        if url.as_str() == ASLEEP {
            // Not where the user has gone.
            return;
        }
        // After a redirect.
        if self.close_if_ad(&webview, &url) {
            return;
        }
        if let Some(index) = self.index(webview.id()) {
            let (before, is_loading) = {
                let tabs = self.tabs.borrow();
                (tabs[index].url.clone(), tabs[index].is_loading)
            };
            if before.as_ref() != Some(&url) {
                let before = before.filter(|_| !is_loading);
                (self.extensions).tab_url_changed(&webview, &url, before.as_ref());
            }
        }
        self.update(&webview, |tab| {
            let is_same_page = tab.url.as_ref().is_some_and(|before| {
                before[..url::Position::AfterQuery] == url[..url::Position::AfterQuery]
            });
            if !is_same_page {
                tab.icon = None;
            }
            tab.has_page |= url.as_str() != "about:blank";
            let is_noted = (tab.noted.as_ref()).is_some_and(|(noted, _)| *noted == url);
            if !is_noted {
                tab.arrived_at = Some(Instant::now());
            }
            // In an extension's page for new tabs the address is still to be typed.
            let is_new = self.extensions.new_tab_page().as_ref() == Some(&url);
            tab.url = (!is_new).then_some(url);
        });
    }

    fn notify_accessibility_tree_update(&self, webview: WebView, update: TreeUpdate) {
        accessible::pages::note(&webview, update);
    }

    fn notify_input_event_handled(
        &self,
        webview: WebView,
        id: InputEventId,
        result: InputEventResult,
    ) {
        self.extensions.input_handled(id);
        if self.save_key.get() == Some(id) {
            self.save_key.set(None);
            let is_free = !result.intersects(
                InputEventResult::DefaultPrevented | InputEventResult::DispatchFailed,
            );
            self.is_save_wanted.set(is_free && self.is_active(&webview));
        }
        if let Some((_, forward)) = self.tab_key.get().filter(|(key, _)| *key == id) {
            self.tab_key.set(None);
            let is_used = result.intersects(
                InputEventResult::Consumed
                    | InputEventResult::DefaultPrevented
                    | InputEventResult::DispatchFailed,
            );
            let has_left = !is_used && self.is_active(&webview);
            self.left_page.set(has_left.then_some(forward));
        }
        if self.awaited_drag.get() == Some(id) {
            self.drag_answer.set(Some((id, result)));
            // The drop goes on in the window's next turn.
            self.window.request_redraw();
        }
        if let Some(index) = self.index(webview.id()) {
            self.tabs.borrow_mut()[index].gate.handled(id);
        }
    }

    fn request_navigation(&self, webview: WebView, request: NavigationRequest) {
        if request.is_top_level && self.close_if_ad(&webview, &request.url) {
            return request.deny();
        }
        // Only the user opens the browser's own pages, which does not come by here.
        if settings_page::is_own(&request.url) && !webview.url().is_some_and(|url| settings_page::is_own(&url)) {
            return request.deny();
        }
        // Frames ask here too, but not for what was just clicked.
        let is_clicked = self.link.borrow().as_ref() == Some(&request.url)
            && self
                .last_input
                .get()
                .is_some_and(|last_input| last_input.elapsed() < OPENING_LIMIT);
        if is_clicked {
            self.update(&webview, |tab| {
                tab.asking_until = Some(Instant::now() + ANSWER_LIMIT)
            });
            self.window.request_redraw();
            // The page may be there already. The tab gets it in its next turn.
            if request.is_top_level
                && request.is_plain
                && self.is_active(&webview)
                && let Some(next) = self.next_page.get()
                && next.click(&webview, &request.url)
            {
                return request.deny();
            }
        }
        request.allow();
    }

    fn notify_link_to_prepare(&self, webview: WebView, link: Option<(Url, bool)>) {
        let Some(next) = self.next_page.get().filter(|_| self.is_active(&webview)) else {
            return;
        };
        let from = webview.url();
        // The engine has looked at the rest.
        let link = link.filter(|(url, _)| {
            let is_same_site = from.as_ref().is_some_and(|from| from.origin() == url.origin());
            is_same_site && next_page::is_plain(url)
        });
        next.over(from, link);
        self.window.request_redraw();
    }

    fn notify_page_title_changed(&self, webview: WebView, title: Option<String>) {
        self.update(&webview, |tab| match tab.sleep {
            Sleep::Falling | Sleep::Asleep => {}
            // Not before the page has its own.
            Sleep::Waking { .. } if title.is_none() => {}
            Sleep::Awake | Sleep::Asked | Sleep::Waking { .. } => {
                let is_settled = !tab.is_loading
                    && (tab.loaded_at).is_some_and(|loaded_at| loaded_at.elapsed() >= SETTLED_AFTER);
                tab.is_lively |= is_settled && tab.left_at.is_some();
                tab.title = title.unwrap_or_default();
                // Pages can change their address and title at once, and the title comes first. A
                // little later they fit together.
                let is_new =
                    (tab.noted.as_ref()).is_some_and(|(_, at)| at.elapsed() < SETTLED_AFTER);
                if is_new && tab.arrived_at.is_none() {
                    tab.arrived_at = Some(Instant::now());
                }
            }
        });
    }

    fn notify_favicon_changed(&self, webview: WebView) {
        if self.sleep_of(&webview) != Sleep::Awake && webview.favicon().is_none() {
            return;
        }
        let size = (strip::ICON * self.window.scale_factor()).round() as u32;
        let icon = webview
            .favicon()
            .and_then(|image| picture::favicon(&image, size));
        self.update(&webview, |tab| tab.icon = icon.map(Arc::new));
        if let Some(url) = webview.url() {
            self.new_icons.borrow_mut().push((url, webview));
        }
    }

    fn show_console_message(&self, page: WebView, level: servo::ConsoleLogLevel, message: String) {
        if self.extensions.is_controlled(page.id()) {
            let context = self.inspector.main_context(page.id()).unwrap_or_default();
            let (method, params) = console_event(level, &message, context);
            self.inspector.emit(page.id(), method, params);
        }
        if self.devtools_open.get() && self.is_active(&page)
            && let Some(log) = self.console.borrow().as_ref()
        {
            if log.record(level, &message) {
                self.window.request_redraw();
            }
        }
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        if self.has_slept(&webview, status) {
            return;
        }
        self.extensions.tab_load_status(&webview, status);
        let is_loading = matches!(status, LoadStatus::Started | LoadStatus::HeadParsed);
        self.update(&webview, |tab| {
            tab.is_loading = is_loading;
            tab.loaded_at = (status == LoadStatus::Complete).then(Instant::now);
            tab.has_head = status == LoadStatus::HeadParsed;
            tab.asking_until = None;
        });
        if status == LoadStatus::Complete {
            self.look(&webview);
        }
        if status == LoadStatus::Complete && self.loaded_at.get().is_none() {
            self.loaded_at.set(Some(Instant::now()));
        }
    }

    fn notify_leaving(&self, webview: WebView, is_leaving: bool) {
        self.update(&webview, |tab| {
            let is_sleeping = matches!(tab.sleep, Sleep::Falling | Sleep::Asleep);
            tab.is_leaving = is_leaving && !is_sleeping;
            // It has come, or it was no page after all.
            if !is_leaving {
                tab.asking_until = None;
            }
        });
        self.window.request_redraw();
    }

    fn notify_page_changed(&self, webview: WebView) {
        // Reload sets Started directly. Swap logs here before the new document can log,
        // even if it runs scripts before the next browser update.
        if self.is_active(&webview) {
            self.document_generation.set(self.document_generation.get().wrapping_add(1));
            if self.devtools_open.get() {
                self.console.replace(Some(Default::default()));
            }
        }
        self.update(&webview, |tab| {
            tab.gate.clear();
            tab.blocked = Blocked::default();
            tab.protected = Protected::default();
            // Another page has to ask anew.
            tab.captures = Captures::default();
        });
        self.notifications.page_gone(webview.id());
        capture::forget_watchers(webview.id());
        self.is_changed.set(true);
        self.window.request_redraw();
        self.cancel_passkey(webview);
    }

    fn notify_history_changed(&self, webview: WebView, urls: Vec<Url>, current: usize) {
        let is_empty = urls.get(current).is_some_and(|url| url.as_str() == ASLEEP);
        // Whether the back and forward buttons work.
        let mut beyond = None;
        self.update(&webview, |tab| {
            // Whoever goes on from here does not come to what was there before.
            if current > tab.history.1 {
                beyond = tab.beyond.take();
            }
            tab.history = (urls, current);
        });
        if let Some(mut beyond) = beyond {
            self.leave_all(&mut beyond);
        }
        // Without this, a tab could fall asleep forever and stay white.
        let status = webview.load_status();
        if self.sleep_of(&webview).missed(is_empty, status) {
            self.notify_load_status_changed(webview, status);
        }
    }

    fn notify_left_pages_gone(&self, webview: WebView) {
        self.forget_neighbour(webview.id());
        self.release_soon();
    }

    fn notify_status_text_changed(&self, webview: WebView, text: Option<String>) {
        if !self.is_active(&webview) {
            return;
        }
        *self.link.borrow_mut() = text.and_then(|text| Url::parse(&text).ok());
    }

    fn notify_cursor_changed(&self, webview: WebView, _: Cursor) {
        self.update_cursor(&webview);
    }

    fn notify_closed(&self, webview: WebView) {
        if let Some(index) = self.index(webview.id()) {
            self.close(index);
        }
    }

    fn show_notification(&self, webview: WebView, notification: Notification) {
        self.notifications.show(Some(webview.id()), notification);
    }

    fn close_notification(&self, webview: WebView, notification: NotificationId) {
        self.notifications.close(Some(webview.id()), notification);
    }

    fn request_focus(&self, webview: WebView, is_for_worker: bool) {
        self.notifications.request_focus(webview.id(), is_for_worker);
    }

    fn handle_small_window(&self, webview: WebView, id: u64, message: SmallWindowMessage) {
        let (is_first, offer) = match message {
            SmallWindowMessage::Offer(offer) => (true, Some((id, offer))),
            SmallWindowMessage::Withdraw => (false, None),
            _ => {
                return self.small_windows.borrow_mut().push((webview.id(), id, message));
            }
        };
        self.update(&webview, |tab| {
            tab.film_offers.retain(|(other, _)| *other != id);
            if is_first && tab.film_offers.len() == MOST_FILM_OFFERS {
                tab.film_offers.remove(0);
            }
            tab.film_offers.extend(offer);
        });
        self.window.request_redraw();
    }

    fn notify_protected_media(&self, webview: WebView, is_needed: bool) {
        self.update(&webview, |tab| {
            tab.protected.is_asked = true;
            tab.protected.is_needed |= is_needed;
        });
        self.window.request_redraw();
    }

    fn request_passkey(&self, webview: WebView, request: PasskeyRequest) {
        let news = PasskeyNews::Asked(webview.id(), request);
        self.passkey_news.borrow_mut().push(news);
        self.window.request_redraw();
    }

    fn cancel_passkey(&self, webview: WebView) {
        let news = PasskeyNews::Cancelled(webview.id());
        self.passkey_news.borrow_mut().push(news);
    }

    fn request_capture(&self, webview: WebView, request: CaptureRequest) {
        let mut requests = self.capture_requests.borrow_mut();
        let page = webview.id();
        let its = requests.iter().filter(|(other, ..)| *other == page);
        let Some(number) = self.with_captures(page, |captures, _| captures.page) else {
            return;
        };
        if its.count() < MOST_REQUESTS {
            requests.push((page, number, request));
        }
        self.window.request_redraw();
    }

    fn request_capture_devices(&self, webview: WebView, request: CaptureDevicesRequest) {
        let origin = request.origin.clone();
        capture::list_devices(webview.id(), request, |kind| self.may_capture(&webview, &origin, kind) == Some(true));
    }

    fn watch_capture_devices(&self, webview: WebView, on_change: GenericCallback<()>) {
        if self.has(webview.id()) {
            capture::watch(webview.id(), on_change);
        }
    }

    fn capture_permission(
        &self,
        webview: WebView,
        origin: ImmutableOrigin,
        kind: CaptureKind,
    ) -> Option<bool> {
        self.may_capture(&webview, &origin, kind)
    }

    fn request_unload(&self, webview: WebView, request: AllowOrDenyRequest) {
        if self.index(webview.id()).is_some() {
            self.unload_requests.borrow_mut().push((webview.id(), request));
            self.window.request_redraw();
        }
    }

    fn request_permission(&self, webview: WebView, request: PermissionRequest) {
        let page = webview.id();
        let kind = Kind::of(request.feature());
        let (Some(kind), Some(origin)) = (kind, request.origin().cloned()) else {
            return request.deny();
        };
        // These are asked about once the page wants to open one.
        if matches!(kind, Kind::Camera | Kind::Microphone) {
            return request.deny();
        }
        match self.may(page, &origin, kind) {
            Some(true) => return request.allow(),
            Some(false) => return request.deny(),
            None => {}
        }
        // Many sites ask about notifications before anybody could know why. They have to wait for
        // a click, and can ask again then.
        let is_pressed = (self.index(page))
            .is_some_and(|index| self.tabs.borrow()[index].gate.is_open());
        let found = self.with_captures(page, |captures, _| {
            (captures.page, captures.of_page.is_put_off(&origin, kind))
        });
        let mut wishes = self.permission_wishes.borrow_mut();
        let count = wishes.iter().filter(|wish| wish.page == page).count();
        match found {
            Some((number, false))
                if count < MOST_REQUESTS && (is_pressed || kind != Kind::Notifications) =>
            {
                wishes.push(Wish { page, number, origin, kind, request });
                self.window.request_redraw();
            }
            _ => request.deny(),
        }
    }

    fn site_permission(
        &self,
        webview: WebView,
        origin: ImmutableOrigin,
        feature: PermissionFeature,
    ) -> Option<bool> {
        self.may(webview.id(), &origin, Kind::of(feature)?)
    }

    fn request_outside_link(&self, webview: WebView, link: OutsideLink) {
        self.leads_to_app(&webview, link);
    }

    fn notify_print_requested(&self, webview: WebView) {
        self.print_request.set(Some(webview.id()));
        self.window.request_redraw();
    }

    /// The tab stays, and reloading brings its page back.
    fn notify_crashed(&self, webview: WebView, reason: String, _: Option<String>) {
        static CRASHES: AtomicU64 = AtomicU64::new(0);

        let no_sandbox = no_sandbox::reason();
        let crash = CRASHES.fetch_add(1, Ordering::Relaxed);
        match &no_sandbox {
            Some(reason) => eprintln!("sanderling: no sandbox, so no page: {reason}"),
            None => {
                self.set_film_outside(webview.id(), false);
                self.update(&webview, |tab| tab.film_offers.clear());
                eprintln!("sanderling: a page crashed: {reason}");
                if crate::browser::has_sandbox() {
                    crashes::note_page(&reason);
                }
            }
        }
        self.update(&webview, |tab| {
            tab.title = match no_sandbox {
                Some(_) => no_sandbox::HEADING.into(),
                None => "This page crashed. Reload it to try again.".into(),
            };
            tab.crash = no_sandbox.is_none().then_some(crash);
            tab.no_sandbox = no_sandbox;
            tab.icon = None;
            tab.is_loading = false;
            tab.is_leaving = false;
            tab.captures = Captures::default();
            if let Some(webview) = tab.webview.take() {
                webview.hide();
                self.leaving.borrow_mut().push(webview);
            }
        });
        self.is_switched.set(true);
    }

    fn notify_fullscreen_state_changed(&self, webview: WebView, is_fullscreen: bool) {
        if self.is_active(&webview) {
            self.set_fullscreen(is_fullscreen);
            // Also if the person had it already: this can still be a page that poses as another.
            self.filled_since.set(is_fullscreen.then(Instant::now));
            self.window.request_redraw();
        }
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let Some(opener) = self.may_open(&parent, &request) else {
            return;
        };
        // Without one the tab would count as empty, and the address bar would take the keyboard.
        let url = request
            .url
            .clone()
            .or_else(|| Url::parse("about:blank").ok());
        let webview = self.prepare(request.builder(self.area.clone())).build();
        webview.notify_theme_change(self.theme.get());
        webview.set_page_zoom(self.zoom.get());
        let index = self
            .index(parent.id())
            .map_or(self.count(), |parent| parent + 1);
        // The two pages can reach each other.
        self.update(&parent, |tab| tab.must_stay = true);
        let tab = Tab {
            webview: Some(webview),
            url,
            is_from_link: true,
            must_stay: true,
            opener: Some(opener),
            ..Tab::default()
        };
        let page = tab.webview.as_ref().map(WebView::id);
        self.add(index, tab, true);
        if let Some(page) = page {
            self.extensions.tab_opened(parent.id(), page);
        }
    }

    fn show_embedder_control(&self, webview: WebView, control: EmbedderControl) {
        if let EmbedderControl::SimpleDialog(dialog) = &control
            && self.inspector.is_watched(webview.id())
        {
            let frame = net::inspector::frame_of(webview.id());
            let dialog = dialog_event(&webview, dialog, &frame);
            self.dialogs.borrow_mut().insert(webview.id(), dialog);
        }
        self.controls.borrow_mut().push((webview.id(), control));
        self.window.request_redraw();
    }

    fn request_authentication(&self, webview: WebView, request: AuthenticationRequest) {
        self.sign_in_requests
            .borrow_mut()
            .push((webview.id(), request));
        self.window.request_redraw();
    }

    fn hide_embedder_control(&self, _: WebView, id: EmbedderControlId) {
        self.hidden_controls.borrow_mut().push(id);
        self.window.request_redraw();
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        if message.world == inspect::WORLD {
            return self.inspector.handle(&webview, message, request);
        }
        if message.world == focus::WORLD {
            if message.is_top_level {
                self.focus_answers.borrow_mut().push((webview.id(), message.url, message.body));
                self.window.request_redraw();
            }
            return request.success(String::new());
        }
        self.extensions.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.inspector.document_closed(document);
        self.extensions.document_closed(document);
    }
}

/// Whether both are of one site. Hosts without a domain, such as `127.0.0.1`, are their own.
pub fn is_of_same_site(one: &Url, other: &Url) -> bool {
    one.host().is_some() && one.host() == other.host() || is_same_site(one, other)
}

/// For the focus mode
impl Tabs {
    /// Runs a script in a page and its frames, in a world that the page can't see or change.
    pub fn run_for_focus(&self, tab: WebViewId, script: &str) {
        let world = UserScriptWorld {
            name: focus::WORLD.into(),
            prelude: Default::default(),
            in_page: false,
        };
        let script = UserScript::new(script.into(), None).in_world(world);
        self.content.add_script(Rc::new(script.now_in(tab)));
    }
}

/// Links for other apps
impl Tabs {
    pub fn url_of(&self, page: WebViewId) -> Option<Url> {
        self.url_at(self.index(page)?)
    }

    /// The user wants to open such an address.
    fn ask_about_app(&self, url: Url) {
        self.app_links.borrow_mut().push(AppLink {
            page: self.page().map(|page| page.id()),
            url,
            from: None,
            is_from_user: true,
        });
        self.window.request_redraw();
    }

    /// A page leads there. It can do that once by itself, as for a sign-in that ends in an app, and
    /// then once after each click or key.
    fn leads_to_app(&self, webview: &WebView, link: OutsideLink) {
        let Some(index) = self.index(webview.id()) else {
            return;
        };
        // The origin of a sandboxed page is not an address.
        let from = Url::parse(&link.from.ascii_serialization()).ok();
        let (may_ask, was_going) = {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[index];
            // Frames of others, such as advertising, always need a click.
            let is_foreign = link.is_in_frame
                && !matches!((&from, &tab.url), (Some(from), Some(url)) if is_of_same_site(from, url));
            let may_ask = !tab.has_led_to_app
                && (!(link.needs_press || is_foreign) || tab.gate.is_open());
            tab.has_led_to_app |= may_ask;
            let was_going = !link.is_in_frame
                && (!tab.has_page || tab.is_leaving || tab.url != webview.url());
            (may_ask, was_going)
        };
        if was_going {
            // The page that was there stays, or the tab closes if there was none.
            self.download_started(webview.id());
        }
        if may_ask {
            let page = match self.has(webview.id()) {
                true => Some(webview.id()),
                false => self.page().map(|page| page.id()),
            };
            self.app_links.borrow_mut().push(AppLink {
                page,
                url: link.url.into_url(),
                from,
                is_from_user: false,
            });
        }
        self.window.request_redraw();
    }
}

/// Whether the same people own both.
fn is_same_site(one: &Url, other: &Url) -> bool {
    match (one.domain(), other.domain()) {
        (Some(one), Some(other)) => one == other || reg_suffix(one) == reg_suffix(other),
        _ => false,
    }
}

// Windows that pages open
impl Tabs {
    /// A press of a mouse button or a key, or the end of it, was sent to the active page.
    /// `link` is the one that was pressed on.
    pub fn note_page_input(&self, id: InputEventId, is_down: bool, link: Option<Url>) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            if is_down {
                tab.gate.pressed(id, link);
                tab.pressed_on = tab.url.clone();
                tab.opener = None;
                tab.has_led_to_app = false;
            } else {
                tab.gate.released(id);
            }
        }
    }

    /// The user has done something with the active page that it hears about in another way.
    pub fn note_action(&self) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            tab.gate.acted();
            tab.pressed_on = tab.url.clone();
            tab.opener = None;
            tab.has_led_to_app = false;
        }
    }

    /// The same for a page that need not be the active one: the user has clicked on a notification of
    /// it.
    pub fn note_action_on(&self, page: WebViewId) {
        if let Some(index) = self.index(page) {
            self.tabs.borrow_mut()[index].gate.acted();
        }
    }

    /// Decides about a window that a page wants to open. Returns who opens it if that is fine.
    fn may_open(&self, parent: &WebView, request: &CreateNewWebViewRequest) -> Option<Opener> {
        let index = self.index(parent.id())?;
        if request.url.as_ref().is_some_and(settings_page::is_own) {
            return None;
        }
        let mut tabs = self.tabs.borrow_mut();
        let tab = &mut tabs[index];
        // An empty page is at the address of the one that opened it.
        let page = parent.url().or_else(|| tab.url.clone());
        let page = match (page, &tab.opener) {
            (Some(page), _) if page.scheme() != "about" => Some(page),
            (_, Some(opener)) => Some(opener.url.clone()),
            (page, None) => page,
        };
        let page = page.unwrap_or_else(|| Url::parse("about:blank").expect("is an address"));
        let is_free = !self.blocks_pop_ups.get()
            || page.scheme() == SCHEME
            || site(&page).is_some_and(|site| self.pop_ups_allowed_on.borrow().contains(&site));
        let url = request.url.as_ref();
        if !is_free {
            let is_ad = url.is_some_and(|url| self.ad_blocker.blocks_window(&page, url));
            // An advertisement also uses up the click, so that no other takes its place.
            if !tab.gate.opens(url, request.has_activation) || is_ad {
                // Someone who has clicked such a link waits for something.
                let is_link = url.is_some() && self.link.borrow().as_ref() == url;
                tab.blocked.add(url, !is_ad || is_link);
                self.is_changed.set(true);
                self.window.request_redraw();
                return None;
            }
        }
        Some(Opener {
            tab: tab.id,
            url: page,
        })
    }

    /// Many windows open empty or somewhere harmless, and go to the advertisement then. Closes the
    /// tab if it is one of these, and the user has not done anything in it yet.
    fn close_if_ad(&self, webview: &WebView, url: &Url) -> bool {
        let Some(index) = self.index(webview.id()) else {
            return false;
        };
        let opener = {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[index];
            let is_ad = tab.opener.as_ref().is_some_and(|opener| {
                let is_free = !self.blocks_pop_ups.get()
                    || site(&opener.url)
                        .is_some_and(|site| self.pop_ups_allowed_on.borrow().contains(&site));
                !is_free && self.ad_blocker.blocks_window(&opener.url, url)
            });
            if !is_ad {
                return false;
            }
            // Nobody wants it back.
            tab.url = None;
            tab.opener.take()
        };
        if let Some(from) = opener.and_then(|opener| self.index_of(opener.tab)) {
            self.tabs.borrow_mut()[from].blocked.add(Some(url), false);
            if index == self.active.get() {
                self.activate(from);
            }
        }
        if self.count() > 1 {
            self.close(index);
        } else {
            // The window stays, with an empty tab.
            let tab = std::mem::take(&mut self.tabs.borrow_mut()[index]);
            if let Some(webview) = tab.webview {
                self.leave(webview);
            }
            self.is_switched.set(true);
            self.window.request_redraw();
        }
        true
    }

    /// What the active page has to do with protected films, if the user has not been told yet.
    pub fn protected_news(&self) -> Option<Protected> {
        let tabs = self.tabs.borrow();
        let tab = tabs.get(self.active.get())?;
        Some(tab.protected).filter(|protected| protected.is_asked && !protected.is_told)
    }

    /// Call this when the user is told about them. That is once for each page.
    pub fn tell_of_protected(&self) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            tab.protected.is_told = true;
        }
    }

    pub fn has_told_of_protected(&self) -> bool {
        let tabs = self.tabs.borrow();
        tabs.get(self.active.get()).is_some_and(|tab| tab.protected.is_told)
    }

    /// The windows that the active page may not open.
    pub fn blocked_pop_ups(&self) -> Blocked {
        let tabs = self.tabs.borrow();
        tabs.get(self.active.get())
            .map_or(Blocked::default(), |tab| tab.blocked.clone())
    }

    /// Whether the user has to be told about them. True only once for each page.
    pub fn take_pop_up_news(&self) -> bool {
        let mut tabs = self.tabs.borrow_mut();
        let Some(tab) = tabs.get_mut(self.active.get()) else {
            return false;
        };
        let is_news = tab.blocked.is_news && !tab.blocked.is_told;
        tab.blocked.is_told |= is_news;
        is_news
    }

    /// The user wants to see one of them after all. It opens without a tie to the page.
    pub fn open_blocked(&self, url: Url) {
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            let blocked = &mut tab.blocked;
            blocked.urls.retain(|other| *other != url);
            blocked.count = blocked.count.saturating_sub(1);
        }
        self.open(Some(url), true);
    }
}

/// Films that only play with a key, which this browser cannot have.
#[derive(Clone, Copy, Default)]
pub struct Protected {
    /// Whether the page asked if there are any keys. Many do that without having such a film.
    is_asked: bool,
    /// Whether it has one.
    pub is_needed: bool,
    is_told: bool,
}

impl Blocked {
    fn add(&mut self, url: Option<&Url>, is_unclear: bool) {
        self.is_news |= is_unclear;
        self.count += 1;
        if let Some(url) = url
            && matches!(url.scheme(), "http" | "https")
            && self.urls.len() < MOST_BLOCKED
            && !self.urls.contains(url)
        {
            self.urls.push(url.clone());
        }
    }
}

impl Tabs {
    fn update_cursor(&self, webview: &WebView) {
        if self.is_active(webview) {
            self.show_cursor(webview.cursor());
        }
    }

    pub fn show_cursor(&self, cursor: Cursor) {
        match crate::keys::cursor(cursor) {
            Some(cursor) => {
                self.window.set_cursor(cursor);
                self.window.set_cursor_visible(true);
            }
            None => self.window.set_cursor_visible(false),
        }
    }

    /// The site to tell the person about, if a page has just filled the screen.
    pub fn fills_screen(&self) -> Option<String> {
        self.filled_since.get()?;
        let url = self.page()?.url();
        let host = url.as_ref().and_then(|url| url.host_str());
        Some(host.unwrap_or_default().to_owned())
    }

    pub fn set_fullscreen(&self, is_fullscreen: bool) {
        if self.is_fullscreen.replace(is_fullscreen) == is_fullscreen {
            return;
        }
        let fullscreen = is_fullscreen.then_some(winit::window::Fullscreen::Borderless(None));
        self.window.set_fullscreen(fullscreen);
        self.resize();
        self.window.request_redraw();
    }
}

impl extensions::Tabs for Tabs {
    fn all(&self) -> Vec<WebView> {
        self.webviews()
    }

    fn active(&self) -> Option<WebViewId> {
        Some(self.page()?.id())
    }

    fn asleep(&self, tab: WebViewId) -> Option<(Url, String)> {
        let tabs = self.tabs.borrow();
        let tab = &tabs[self.index(tab)?];
        matches!(tab.sleep, Sleep::Falling | Sleep::Asleep | Sleep::Waking { .. })
            .then(|| Some((tab.url.clone()?, tab.title.clone())))?
    }

    fn open(&self, url: Url, active: bool) -> Result<WebView, String> {
        // The page that is ready could not move while Servo hands over what an extension asks.
        Tabs::open_new(self, Some(url), active).ok_or_else(|| "The tab did not open.".into())
    }

    fn activate(&self, tab: WebViewId) -> Result<(), String> {
        let index = self.index(tab).ok_or("There is no such tab.")?;
        Tabs::activate(self, index);
        Ok(())
    }

    fn close(&self, tab: WebViewId) -> Result<(), String> {
        let index = self.index(tab).ok_or("There is no such tab.")?;
        Tabs::close(self, index);
        Ok(())
    }

    fn is_pinned(&self, tab: WebViewId) -> bool {
        let index = self.index(tab);
        index.is_some_and(|index| Tabs::is_pinned(self, index))
    }

    fn set_pinned(&self, tab: WebViewId, is_pinned: bool) -> Result<(), String> {
        let index = self.index(tab).ok_or("There is no such tab.")?;
        Tabs::set_pinned(self, index, is_pinned);
        Ok(())
    }

    fn move_to(&self, tab: WebViewId, index: usize) -> Result<(), String> {
        let from = self.index(tab).ok_or("There is no such tab.")?;
        Tabs::move_tab(self, from, index.min(self.count() - 1));
        Ok(())
    }

    fn open_popup(&self, extension_id: &str) -> Result<(), String> {
        *self.popup_wanted.borrow_mut() = Some(extension_id.to_owned());
        self.window.request_redraw();
        Ok(())
    }
}

/// Cameras, microphones and screens.
impl Tabs {
    fn may_capture(
        &self,
        webview: &WebView,
        origin: &ImmutableOrigin,
        kind: CaptureKind,
    ) -> Option<bool> {
        let tabs = self.tabs.borrow();
        let Some(index) = self.index(webview.id()) else {
            return Some(false);
        };
        let tab = &tabs[index];
        let stored = permissions::stored();
        tab.captures.permission(tab.page_url().as_ref(), origin, kind, &stored)
    }

    /// Does something with what a page has. It also gets where the page is.
    pub fn with_captures<T>(
        &self,
        page: WebViewId,
        act: impl FnOnce(&mut Captures, Option<Url>) -> T,
    ) -> Option<T> {
        let index = self.index(page)?;
        let tab = &mut self.tabs.borrow_mut()[index];
        let url = tab.page_url();
        Some(act(&mut tab.captures, url))
    }

    /// The tabs whose pages have something open now, with who has what.
    pub fn capturing(&self) -> Vec<(TabId, ImmutableOrigin, CaptureKind)> {
        let tabs = self.tabs.borrow();
        let of_tab = |tab: &Tab| -> Vec<_> {
            let running = tab.captures.running();
            running.map(|open| (tab.id, open.origin.clone(), open.kind)).collect()
        };
        tabs.iter().flat_map(of_tab).collect()
    }

    /// The pages with a camera or a microphone, also while it is still being opened.
    pub fn heard_or_seen(&self) -> HashSet<(WebViewId, ImmutableOrigin)> {
        let tabs = self.tabs.borrow();
        let of_tab = |tab: &Tab| -> Vec<_> {
            let Some(page) = tab.webview.as_ref().map(|webview| webview.id()) else {
                return Vec::new();
            };
            let opened = tab.captures.opened();
            let opened = opened
                .filter(|open| matches!(open.kind, CaptureKind::Camera | CaptureKind::Microphone));
            opened.map(|open| (page, open.origin.clone())).collect()
        };
        tabs.iter().flat_map(of_tab).collect()
    }

    /// Lets go of what has ended. Returns the pages that get nothing because of the system's
    /// settings.
    pub fn clean_up_captures(&self) -> Vec<(WebViewId, Access)> {
        let mut tabs = self.tabs.borrow_mut();
        let denied = tabs.iter_mut().filter_map(|tab| {
            let access = tab.captures.clean_up()?;
            Some((tab.webview.as_ref()?.id(), access))
        });
        denied.collect()
    }

    /// The user wants no page of this window to go on with cameras and such, and no extension to
    /// control one.
    pub fn stop_captures(&self) {
        self.extensions.stop_control(|page| self.has(page));
        for tab in self.tabs.borrow_mut().iter_mut() {
            if tab.captures.is_busy() {
                tab.captures.stop();
            }
        }
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    /// What the user has said for good is another now.
    pub fn permissions_changed(&self) {
        let stored = permissions::stored();
        for tab in self.tabs.borrow_mut().iter_mut() {
            tab.captures.stored_changed(&stored);
        }
        self.window.request_redraw();
    }

    /// Whether a page, or a frame in it, may do something now. None if the user has to be asked.
    pub fn may(&self, page: WebViewId, origin: &ImmutableOrigin, kind: Kind) -> Option<bool> {
        let stored = permissions::stored();
        let permission = self.with_captures(page, |captures, url| {
            captures.of_page.permission(url.as_ref(), origin, kind, &stored)
        });
        permission.unwrap_or(Some(false))
    }

    /// Pages do not remember what was said to them about something, as it was now decided for good.
    pub fn forget_answers(&self, site: &str, kind: Kind) {
        for tab in self.tabs.borrow_mut().iter_mut() {
            tab.captures.of_page.forget(site, kind);
        }
    }

    /// Whether the user has not been told yet why a page does not know where they are.
    pub fn tell_once_of_location(&self, page: WebViewId) -> bool {
        let was_told = self.with_captures(page, |captures, _| {
            std::mem::replace(&mut captures.of_page.is_told_of_location, true)
        });
        was_told == Some(false)
    }
}

/// The page that is loaded before the user opens it.
impl Tabs {
    fn look_ahead(&self, now: Instant) -> Option<Instant> {
        let ahead = self.ahead.get()?;
        // One that waits to be chosen after a start gets the page then.
        let has_tab = (self.tabs.borrow().iter())
            .filter(|tab| tab.webview.is_some())
            .any(|tab| tab.url.as_ref().is_some_and(|url| ahead.is_same_site(url)));
        let is_calm = !self.is_loading() && self.used_at.get() + CALM <= now;
        let make = |url, keeper| {
            let webview = self.new_page_for(url, Some(keeper as Rc<dyn WebViewDelegate>));
            // It would be on top of the tab otherwise.
            webview.hide();
            webview
        };
        let next = ahead.tick(
            now,
            &self.servo,
            &self.window,
            &self.extensions,
            is_calm,
            has_tab,
            make,
        );
        match next {
            Next::Never => None,
            Next::At(time) => Some(time),
            Next::Settled(time) => {
                self.release_soon();
                Some(time)
            }
            Next::LetGo(webview) => {
                self.leave(webview);
                None
            }
        }
    }

    /// Whether the page is wanted. Call this when the setting has changed.
    pub fn want_ahead(&self, is_wanted: bool) {
        let gone = self.ahead.get().and_then(|ahead| ahead.want(is_wanted));
        if let Some(webview) = gone {
            self.leave(webview);
        }
        self.window.request_redraw();
    }

    /// Lets the page go, because the user has deleted what it is made of.
    pub fn end_ahead(&self) {
        if let Some(webview) = self.ahead.get().and_then(|ahead| ahead.end()) {
            self.leave(webview);
        }
    }

    /// A tab with the page that is ready for this address, if there is one.
    fn ready_tab(&self, url: &Url) -> Option<Tab> {
        let this = self.this.upgrade()?;
        let ahead = self.ahead.get()?;
        let ready = ahead.take(&self.servo, url)?;
        Some(self.tab_of(ready.webview, ready.history, url, this))
    }

    /// A tab with a page that was loaded before anybody has opened it.
    fn tab_of(&self, webview: WebView, history: (Vec<Url>, usize), url: &Url, this: Rc<Self>) -> Tab {
        webview.move_to(self.area.clone(), this);
        self.fit(&webview);
        webview.set_page_zoom(self.zoom.get());
        let status = webview.load_status();
        let page = webview.url().filter(|url| url.as_str() != "about:blank");
        Tab {
            title: webview.page_title().unwrap_or_default(),
            is_loading: matches!(status, LoadStatus::Started | LoadStatus::HeadParsed),
            has_head: status == LoadStatus::HeadParsed,
            has_page: page.is_some(),
            url: Some(page.unwrap_or_else(|| url.clone())),
            history,
            // It counts as visited from now on.
            arrived_at: Some(Instant::now()),
            webview: Some(webview),
            ..Tab::default()
        }
    }

    /// Puts it into the place of an empty tab.
    fn fill(&self, index: usize, ready: Tab) {
        let webview = ready.webview.clone();
        let before = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(index) else { return };
            let ready = Tab {
                id: tab.id,
                color: tab.color,
                is_pinned: tab.is_pinned,
                left_at: tab.left_at,
                ..ready
            };
            std::mem::replace(tab, ready).webview
        };
        if let Some(before) = before {
            self.leave(before);
        }
        if let Some(webview) = webview {
            webview.show();
            self.tell_of_ready(&webview);
        }
        self.is_switched.set(true);
        self.is_changed.set(true);
    }

    /// Catches up on what a page has said before it was in a tab.
    fn tell_of_ready(&self, webview: &WebView) {
        self.notify_favicon_changed(webview.clone());
        if webview.load_status() == LoadStatus::Complete {
            self.extensions.tab_load_status(webview, LoadStatus::Complete);
        }
    }
}

/// The page behind a link, prepared before the click. See [`next_page`].
impl Tabs {
    fn look_for_next_page(&self, now: Instant) -> Option<Instant> {
        let next = self.next_page.get()?;
        let active = self.page();
        if let Some(gone) = next.stale(now, active.as_ref()) {
            self.leave(gone);
        }
        if let Some(page) = next.clicked() {
            if page.is_lost() {
                self.leave(page.webview);
                page.from.load(page.url);
            } else {
                self.show_next_page(page);
            }
            return next.next(now);
        }
        // What an extension knows about a tab is about its webview, and a tab that a program drives
        // has to do what that says and nothing else.
        if let Some(from) = active
            && let Some(url) = next.guess(now, &from)
            && self.extensions.ids().is_empty()
            && !self.extensions.is_controlled(from.id())
            && !self.has_relatives()
        {
            let keeper = Rc::new(next_page::Keeper {
                extensions: self.extensions.clone(),
                window: self.window.clone(),
                history: RefCell::default(),
                has_ended: Cell::default(),
                origin: url.origin(),
            });
            let webview = self.new_page_with(url.clone(), |builder| {
                builder.delegate(keeper.clone()).prepared(&from, next.tells_only_origin())
            });
            webview.hide();
            if let Some(before) = next.put(webview, url, from, keeper) {
                self.leave(before);
            }
        }
        next.next(now)
    }

    /// Whether the active page and that of another tab can reach each other. The other would go on to
    /// talk to the page that is not there any more.
    fn has_relatives(&self) -> bool {
        (self.tabs.borrow().get(self.active.get())).is_none_or(|tab| tab.must_stay)
    }

    /// Puts the page into the active tab, before that which is there now.
    fn show_next_page(&self, page: next_page::Page) {
        let Some(this) = self.this.upgrade() else { return };
        let webview = page.webview;
        let mut tab = self.tab_of(webview.clone(), page.keeper.history.take(), &page.url, this);
        webview.set_page_zoom(page.from.page_zoom());
        // So that it is visible when it hears that it was opened.
        webview.show_in_place_of(&page.from);
        webview.open_prepared();
        {
            let mut tabs = self.tabs.borrow_mut();
            let Some(slot) = tabs.get_mut(self.active.get()) else { return };
            tab.follows(slot);
            let mut before = std::mem::replace(slot, tab);
            let beyond = before.beyond.take();
            slot.behind = Some(Box::new(before));
            drop(tabs);
            if let Some(mut beyond) = beyond {
                self.leave_all(&mut beyond);
            }
        }
        self.change_places(&page.from, Some(&webview));
        self.tell_of_ready(&webview);
        self.limit_neighbours();
    }

    /// Whether a page of the tab can be gone to, in its own history or beside it.
    pub fn can_step(&self, forward: bool) -> bool {
        self.has_neighbour(forward) || self.steps(forward).is_some()
    }

    fn has_neighbour(&self, forward: bool) -> bool {
        let tabs = self.tabs.borrow();
        let tab = tabs.get(self.active.get());
        tab.is_some_and(|tab| if forward { tab.beyond.is_some() } else { tab.behind.is_some() })
    }

    /// Goes back or forward in the active tab.
    pub fn go(&self, forward: bool) {
        let Some(page) = self.page() else { return };
        // What is beyond has replaced what the page itself has after this.
        let steps = self.steps(forward).filter(|_| !forward || !self.has_neighbour(true));
        if let Some(steps) = steps {
            if forward {
                page.go_forward(steps);
            } else {
                page.go_back(steps);
            }
            return;
        }
        let (now, url) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(slot) = tabs.get_mut(self.active.get()) else { return };
            let other = if forward { slot.beyond.take() } else { slot.behind.take() };
            let Some(mut other) = other else { return };
            other.follows(slot);
            let before = Box::new(std::mem::replace(slot, *other));
            if forward {
                slot.behind = Some(before);
            } else {
                slot.beyond = Some(before);
            }
            (slot.webview.clone(), slot.url.clone())
        };
        self.change_places(&page, now.as_ref());
        match (now, url) {
            (Some(now), _) => self.fit(&now),
            // It could not be kept.
            (None, Some(url)) => {
                let beside = |tab: &mut Tab| (tab.behind.take(), tab.beyond.take());
                let index = self.active.get();
                let kept = self.tabs.borrow_mut().get_mut(index).map(beside);
                self.load(url);
                if let (Some(tab), Some(kept)) = (self.tabs.borrow_mut().get_mut(index), kept) {
                    (tab.behind, tab.beyond) = kept;
                }
            }
            (None, None) => {}
        }
        self.limit_neighbours();
    }

    /// Hides one page of the tab and shows another.
    fn change_places(&self, before: &WebView, now: Option<&WebView>) {
        before.notify_input_event(servo::InputEvent::MouseLeftViewport(
            MouseLeftViewportEvent::default(),
        ));
        before.set_focused(false);
        before.set_left(true);
        match now {
            Some(now) => {
                now.set_left(false);
                now.show_in_place_of(before);
            }
            None => before.hide(),
        }
        self.link.take();
        self.is_switched.set(true);
        self.is_changed.set(true);
        self.window.request_redraw();
    }

    /// Lets go of pages beside that of the active tab that are too many.
    fn limit_neighbours(&self) {
        let mut gone = Vec::new();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(self.active.get()) {
            tab.limit_neighbours(NEIGHBOURS, &mut gone);
        }
        gone.into_iter().for_each(|webview| self.leave(webview));
    }

    /// A page beside that of a tab can't be kept any more. Its address stays.
    fn forget_neighbour(&self, id: WebViewId) {
        let mut gone = Vec::new();
        for tab in self.tabs.borrow_mut().iter_mut() {
            tab.for_neighbours(&mut |tab| {
                gone.extend(tab.webview.take_if(|webview| webview.id() == id));
            });
        }
        gone.into_iter().for_each(|webview| self.leave(webview));
    }

    fn leave_neighbours(&self, tab: &mut Tab) {
        for mut other in [tab.behind.take(), tab.beyond.take()].into_iter().flatten() {
            self.leave_all(&mut other);
        }
    }

    fn leave_all(&self, tab: &mut Tab) {
        if let Some(webview) = tab.webview.take() {
            self.leave(webview);
        }
        self.leave_neighbours(tab);
    }
}

impl Tab {
    /// Takes over what belongs to the place and not to the page.
    fn follows(&mut self, other: &Tab) {
        self.id = other.id;
        self.color = other.color;
        self.is_pinned = other.is_pinned;
        self.left_at = other.left_at;
    }

    fn for_neighbours(&mut self, with: &mut dyn FnMut(&mut Tab)) {
        for other in [&mut self.behind, &mut self.beyond].into_iter().flatten() {
            with(other);
            other.for_neighbours(with);
        }
    }

    fn limit_neighbours(&mut self, limit: usize, gone: &mut Vec<WebView>) {
        for other in [&mut self.behind, &mut self.beyond].into_iter().flatten() {
            if limit == 0 {
                gone.extend(other.webview.take());
            }
            other.limit_neighbours(limit.saturating_sub(1), gone);
        }
    }
}

/// Taking tabs to other windows.
impl Tabs {
    pub fn webview_of(&self, id: TabId) -> Option<WebViewId> {
        let index = self.index_of(id)?;
        Some(self.tabs.borrow()[index].webview.as_ref()?.id())
    }

    /// Its page goes to another window, and the question of the system would stay with this one.
    pub fn cancel_passkeys_of(&self, page: WebViewId) {
        let news = PasskeyNews::Cancelled(page);
        self.passkey_news.borrow_mut().push(news);
    }

    /// Takes a tab out, for [`Self::put_tab`] of another window. Its page goes on. Not to be called
    /// while Servo is running a delegate.
    pub fn take_tab(&self, id: TabId) -> Option<Tab> {
        let index = self.index_of(id)?;
        let mut tab = self.tabs.borrow_mut().remove(index);
        self.leave_neighbours(&mut tab);
        // The one that opened it stays here.
        tab.opener = None;
        if let Some(webview) = &tab.webview {
            webview.notify_input_event(servo::InputEvent::MouseLeftViewport(
                MouseLeftViewportEvent::default(),
            ));
            let page = webview.id();
            if self.print_request.get() == Some(page) {
                self.print_request.set(None);
            }
            self.new_icons
                .borrow_mut()
                .retain(|(_, webview)| webview.id() != page);
            // It is not hidden meanwhile, because its timers would slow down.
        }
        self.link.take();
        let active = self.active.get();
        if index < active {
            self.active.set(active - 1);
        } else if index == active && self.count() > 0 {
            self.activate(active.min(self.count() - 1));
        }
        self.is_changed.set(true);
        self.window.request_redraw();
        Some(tab)
    }

    /// Takes in a tab of another window, and shows it.
    pub fn put_tab(&self, index: usize, tab: Tab) -> Option<TabId> {
        let this = self.this.upgrade()?;
        if let Some(webview) = &tab.webview {
            webview.move_to(self.area.clone(), this);
            self.fit(webview);
        }
        let id = self.add(index.min(self.count()), tab, true);
        self.window.request_redraw();
        Some(id)
    }

    /// Tells a page from elsewhere about this window.
    fn fit(&self, webview: &WebView) {
        webview.set_hidpi_scale_factor(Scale::new(self.window.page_scale() as f32));
        webview.notify_theme_change(self.theme.get());
        webview.resize(self.page_size());
    }

    /// Hands the addresses of closed tabs to the window that the last tab has gone to.
    pub fn hand_closed_to(&self, other: &Self) {
        let mut closed = other.closed.borrow_mut();
        closed.extend(self.closed.take());
        closed.sort_by_key(|(_, at)| *at);
        let surplus = closed.len().saturating_sub(CLOSED_LIMIT);
        closed.drain(..surplus);
    }
}

fn lacks_icon(tab: &Tab) -> bool {
    tab.is_waiting && tab.icon.is_none()
}

/// What a tab is called.
fn name(tab: &Tab) -> String {
    /// More never fits, and drawing takes longer with every letter.
    const LONGEST: usize = 200;
    if !tab.title.is_empty() {
        return tab.title.chars().take(LONGEST).collect();
    }
    match &tab.url {
        Some(url) => crate::address::short(url).chars().take(LONGEST).collect(),
        None => "New tab".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_falls_asleep_and_wakes_in_whatever_order_the_news_come() {
        use LoadStatus::{Complete, HeadParsed, Started};
        // `ASLEEP` was complete before the tab had its address.
        assert!(Sleep::Falling.missed(true, Complete));
        // Only now it begins, or the page before has changed its own address.
        assert!(!Sleep::Falling.missed(true, Started));
        assert!(!Sleep::Falling.missed(false, Complete));
        // The page was on its way, or even complete, before the tab had its address.
        let begun = Sleep::Waking { has_begun: true };
        assert!(begun.missed(false, HeadParsed) && begun.missed(false, Complete));
        assert!(!begun.missed(true, Complete));
        // This is still about `ASLEEP`.
        assert!(!Sleep::Waking { has_begun: false }.missed(false, Complete));
        assert!(!Sleep::Awake.missed(false, Complete) && !Sleep::Asleep.missed(true, Complete));
    }

    #[test]
    fn knows_where_the_user_pressed() {
        let url = |url: &str| Url::parse(url).ok();
        let mut tab = Tab { url: url("https://a.example/"), ..Tab::default() };
        assert!(!tab.was_pressed());
        tab.pressed_on = tab.url.clone();
        assert!(tab.was_pressed());
        // That was on the page before.
        tab.url = url("https://a.example/next");
        assert!(!tab.was_pressed());
    }

    #[test]
    fn sleeps_sooner_without_room() {
        let left_at = Instant::now();
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let (sleeps_at, look_at) = bedtime(left_at, minutes(10), false, left_at);
        assert_eq!((sleeps_at, look_at), (left_at + minutes(10), left_at + minutes(1)));
        // From then on it looks now and then.
        let later = left_at + minutes(5);
        let (sleeps_at, look_at) = bedtime(left_at, minutes(10), false, later);
        assert_eq!((sleeps_at, look_at), (left_at + minutes(10), later + LOOK_FOR_ROOM));
        assert_eq!(bedtime(left_at, minutes(10), true, later).0, left_at + minutes(1));
        // Never later than the user wants.
        let soon = Duration::from_secs(30);
        assert_eq!(bedtime(left_at, soon, true, left_at).0, left_at + soon);
    }
}
