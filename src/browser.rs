//! The window: it passes what the user does to the pages, the strip and the extensions, and puts
//! together what they draw.

pub mod accessible;
mod accompanying;
mod ad_blocking;
mod address_clicks;
mod address_menu;
mod app_links;
mod bookmark_bar;
mod capture;
mod extension_installs;
mod extension_moves;
mod extension_panels;
mod extension_store;
mod capturing;
mod counting;
pub(crate) mod devtools;
mod dropping;
mod finding;
pub mod focusing;
mod importing;
pub mod locating;
mod interface_tree;
mod keyboard;
mod leaving;
mod main_menu;
mod memory_page;
mod moving_tabs;
pub mod own_key;
mod making_models;
#[cfg(feature = "test-updates")]
mod own_key_trial;
mod passkeys;
pub mod permissions;
mod pop_ups;
mod print_page;
mod protected_video;
mod reading;
mod reading_aloud;
mod reporting;
mod saving;
mod settings_page;
mod side_panel;
mod side_tabs;
mod signing_in;
mod starting;
mod suggesting;
mod switching;
mod tab_menu;
mod touching;
mod updating;
mod welcoming;
mod window_frame;
pub(crate) mod windows;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arboard::Clipboard;
use glow::HasContext;
use net::proxy::Rules;
use sanderling::ad_block::AdBlocker;
use sanderling::ad_block::lists::{self, Folders};
use sanderling::downloads::{self, Downloads, State};
use sanderling::extensions::{
    Candidate, Extension, Extensions, Icon, PROXY_FILE, PastQuery, Shortcut, Updater, Visited,
};
use sanderling::measure::Measurement;
use sanderling::memory;
use sanderling::pop_ups::is_press;
use sanderling::proxy::{Proxies, Runner};
use sanderling::{NAME, crashes, spelling};
use servo::small_window::{SmallWindowEvent, SmallWindowMessage};
use servo::{
    DevicePoint, EmbedderControl, EmbedderControlId, EventLoopWaker, InputEvent, JSValue,
    MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent, MouseMoveEvent, Opts, Preferences,
    RenderingContext, Servo, ServoBuilder, Sites, UserContentManager, WheelDelta, WheelEvent,
    WheelMode, WindowRenderingContext, preconnect,
};
use url::Url;
use vello_cpu::Pixmap;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, StartCause, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{CursorIcon, Theme, WindowId};

pub use self::dropping::DragAnswer;
use self::address_clicks::AddressClick;
use self::bookmark_bar::{Choice, Drag};
use self::dropping::Dropping;
use self::extension_installs::Card;
use self::extension_store::store_getter;
use self::keyboard::Spot;
use self::leaving::Leaving;
use self::main_menu::{frame_theme, show_appearance};
use self::own_key::OwnKey;
use self::passkeys::Passkeys;
use self::print_page::Printing;
use self::saving::{From as SavedFrom, Saving};
use self::tab_menu::TabDrag;
use self::updating::OpenTabs;
use self::window_frame::FramePress;
pub use self::windows::Windows;
use self::windows::{Changes, Shared, Start, Wish as WindowWish};
use accessible::Accessible;
use crate::avatars::Avatars;
use crate::address;
use crate::ahead::Ahead;
use crate::next_page::{self, NextPage};
use crate::appearance::SystemTheme;
use crate::bookmarks::{Bookmarks, Place};
use crate::companion::Companion;
use crate::download_list::{DownloadList, Wish};
use crate::editor::Editor;
use crate::files;
use crate::find_bar::FindBar;
use crate::focus::Focus;
use crate::listening::Ear;
use crate::frame::{self, Frame};
use crate::full_screen_note::FullScreenNote;
use crate::history::History;
use crate::import::{self, sign_ins};
use crate::capture_dialog::CaptureDialog;
use crate::import_dialog::{self, ImportDialog};
use crate::keys;
#[cfg(target_os = "macos")]
use crate::mac;
use crate::menu::Menu;
use crate::model_page::making;
use crate::no_sandbox;
use crate::sealing;
use crate::notice::Notice;
use crate::notices::Notices;
use crate::permissions::Kind;
use crate::push::{self, Push};
use crate::web_notifications::{ForWorkers, Opening, WebNotifications};
use crate::on_screen;
use crate::capture_sign::CaptureSign;
use crate::page_control::Control;
use crate::overlay::{Outcome, Overlay, Room};
use crate::page_note::{self, PageNote};
use crate::picture;
use crate::popup::Popup;
use crate::private::{self, PrivateWindows};
use crate::profiles::{self, About, Profile};
use crate::running;
use crate::session::Session;
use crate::reader::Reading;
use crate::settings::{OnDisk, Settings};
use crate::settings_page::{self as page, SettingsPage};
use crate::side::Side;
use crate::side_panel::{Part, SidePanel};
use crate::small_window::{self, SmallWindow};
use crate::sign_in::SignIn;
use crate::start_page::{Shore, StartPage};
use crate::strip::{
    self, BookmarksView, ButtonView, DownloadsView, DropPlace, FocusView, ShieldView, SiteView, Strip, Target,
    UpdateView, View,
};
use crate::suggestions::Suggestions;
use crate::tabs::{PageArea, TabId, Tabs};
use crate::text::Fonts;
use crate::text_field::{Motion, TextField};
use crate::text_size::TextSize;
use crate::updates::{self, Updates};
use crate::usage::Usage;
use crate::whats_new;
use crate::window::{Window, first_size, is_small};

/// How long a loaded page is left alone before its memory is measured.
const SETTLE: Duration = Duration::from_secs(2);
/// A page that always moves would never be measured where drawing takes all of the time.
const LONGEST_DRAWING: Duration = Duration::from_secs(20);
const LAST_WORDS: Duration = Duration::from_millis(50);

/// The file with what pages have downloaded. Give it another name when Servo's `CachedResource`
/// changes, because Servo cannot tell.
const DISK_CACHE: &str = "cache-0.9.0-3.redb";

/// Those of earlier versions, which nothing reads any more. The first ones could have pages from
/// the local network in them, and the last one files that had been cut off.
const EARLIER_DISK_CACHES: [&str; 3] = [
    "cache-0.9.0.sqlite3",
    "cache-0.9.0-2.sqlite3",
    "cache-0.9.0-2.redb",
];

/// How much of what pages have downloaded is kept for the next time, in bytes.
const DISK_CACHE_SIZE: u64 = 256 * 1024 * 1024;

/// How far one notch of the mouse wheel scrolls. The same as in Chrome.
const NOTCH: f64 = 100.0;

/// How many icons of extensions' buttons are kept.
const MOST_ICONS: usize = 64;

/// How long a tab keeps the page that it has left, for the back button. Such a page can hold
/// hundreds of megabytes. After this it is loaded again, except if something was typed there.
const KEEP_LEFT_PAGES_FOR: Duration = Duration::from_secs(5 * 60);

/// Two clicks this close together are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// A click this soon after the button for loading again has become the one for stopping, or the
/// other way round, was meant for the one before.
const TOO_SOON: Duration = Duration::from_millis(300);

/// The steps of the page zoom, in percent. The same as in Chrome.
const ZOOM_STEPS: [f32; 17] = [
    25.0, 33.0, 50.0, 67.0, 75.0, 80.0, 90.0, 100.0, 110.0, 125.0, 150.0, 175.0, 200.0, 250.0,
    300.0, 400.0, 500.0,
];

/// The name of `packaging/linux/sanderling.desktop`.
#[cfg(all(unix, not(target_os = "macos")))]
pub const APP_ID: &str = "sanderling";

pub struct Options {
    /// None opens an empty tab.
    pub url: Option<Url>,
    /// Print one measurement as JSON and exit, without showing a window.
    pub measure: bool,
    /// Save the page to this file as a PDF and exit, without showing a window.
    pub pdf: Option<PathBuf>,
    /// Open on the monitor furthest to the left, without taking focus.
    pub left_monitor: bool,
    /// Do not block ads, whatever the settings say. For comparing.
    pub allow_ads: bool,
    /// Folders with unpacked extensions.
    pub extensions: Vec<PathBuf>,
    /// Whether a window of another profile has started this one.
    pub is_switch: bool,
    /// The tabs from before a restart, which are opened again.
    pub reopen: Option<PathBuf>,
    /// When the process started.
    pub started: Instant,
}

impl Options {
    /// Nobody sees the window, and nothing of the user's is read or kept.
    fn is_hidden(&self) -> bool {
        self.measure || self.pdf.is_some()
    }

    fn is_plain(&self) -> bool {
        !self.is_hidden()
            && !private::is_private()
            && !self.left_monitor
            && !self.allow_ads
            && self.extensions.is_empty()
    }
}

pub fn run(options: Options) -> Result<(), Box<dyn Error>> {
    // Those with options of their own are for trying something, and do not share.
    let only = if options.is_plain() {
        match running::become_only(&data_folder()?, options.url.as_ref())? {
            Some(only) => {
                if let Some(program) = updates::begin() {
                    // The other version would hand everything to this one otherwise.
                    drop(only);
                    return updates::run_instead(&program);
                }
                if options.is_switch {
                    // Several in a row are no sign that this version does not start.
                    updates::starts_again();
                }
                profiles::clean_up();
                Some(only)
            }
            None => {
                updates::was_no_try();
                return Ok(());
            }
        }
    } else {
        updates::hold_place();
        None
    };
    #[cfg(unix)]
    crate::signals::hold();
    let (sender, requests) = mpsc::channel();
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let waker = Waker {
        event_loop: event_loop.create_proxy(),
        is_waking: Arc::default(),
    };
    if let Some(only) = &only {
        let waker = waker.clone();
        only.listen(sender.clone(), move || waker.wake());
    }
    #[cfg(unix)]
    {
        let (sender, waker) = (sender.clone(), waker.clone());
        crate::signals::listen(move || {
            let _ = sender.send(Request::Quit);
            waker.wake();
        });
    }
    if private::is_private() {
        let waker = waker.clone();
        private::listen(sender.clone(), move || waker.wake());
    }
    let mut private_options = Vec::new();
    if options.left_monitor {
        private_options.push("--left-monitor");
    }
    if options.allow_ads {
        private_options.push("--allow-ads");
    }
    let private_windows = PrivateWindows::new(private_options, sender, {
        let waker = waker.clone();
        move || {
            let waker = waker.clone();
            Box::new(move || waker.wake())
        }
    });
    let mut app = App {
        waker,
        requests,
        private_windows,
        #[cfg(target_os = "macos")]
        private_front_number: None,
        last_turn: Instant::now(),
        is_awake: false,
        options,
        shared: None,
        windows: Vec::new(),
        small_window: None,
        small_window_place: None,
        front: None,
        is_front_due: false,
        failure: None,
        drew_for: Duration::ZERO,
        has_settled: false,
        only,
    };
    #[cfg(target_os = "macos")]
    mac::watch_links(app.waker.clone_box());
    #[cfg(target_os = "macos")]
    mac::watch_scripting();
    event_loop.run_app(&mut app)?;
    app.finish()?;
    match app.failure.take() {
        Some(error) => {
            #[cfg(target_os = "linux")]
            {
                // The windows are gone, and the lock is free for the next one.
                drop(app);
                updates::starts_again();
                crate::drawing::start_without_driver(error.as_ref());
            }
            Err(error)
        }
        None => Ok(()),
    }
}

/// Sent to the window's event loop when Servo has work for the main thread.
#[derive(Debug)]
struct Wake;

#[derive(Clone)]
struct Waker {
    event_loop: EventLoopProxy<Wake>,
    /// Whether a `Wake` is on its way that the event loop has not seen yet. One is enough, and
    /// Windows hands them over before input and redraws, which many of them would hold up.
    is_waking: Arc<AtomicBool>,
}

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        if !self.is_waking.swap(true, Ordering::AcqRel) {
            // This fails only once the event loop has closed, when there is nothing left to wake.
            let _ = self.event_loop.send_event(Wake);
        }
    }
}

/// What the mouse was pressed on. Until it is let go, that gets all its movements.
#[derive(Clone, Copy, PartialEq)]
enum Pressed {
    Page,
    Popup,
    /// The page of the side panel.
    Panel,
    List,
    Address,
    Strip,
}

struct Browser {
    /// Before the window goes.
    accessible: Accessible,
    // Dropped in this order: the pages, then the engine, then what they draw on.
    /// The film that another browser plays over the page, and its tab.
    #[cfg(windows)]
    film: Option<(TabId, crate::docked::Docked)>,
    printing: Option<Printing>,
    popup: Option<Popup>,
    side_panel: SidePanel,
    /// The window's title.
    title: String,
    /// Since when there is something new to draw.
    undrawn_since: Option<Instant>,
    /// The window comes before getting ready for pages.
    has_drawn: bool,
    /// Whether the window has got another size since the last time something was drawn.
    is_resized: bool,
    /// For `--pdf`. None before it has started.
    has_saved_pdf: Option<bool>,
    /// Lists, menus and messages of pages. Only those of the active tab show.
    overlays: Vec<Overlay>,
    app_links: app_links::AppLinks,
    /// A 3D model that waits for the user to allow that their key is used for it.
    wanted_model: Option<(servo::WebViewId, String)>,
    focusing: focusing::Focusing,
    leavings: leaving::Leavings,
    capturing: capture::Capturing,
    tabs: Rc<Tabs>,
    servo: Servo,
    strip: Strip,
    /// The list of tabs at the side. None if they are at the top.
    side: Option<Side>,
    fonts: Fonts,
    context: Rc<WindowRenderingContext>,
    window: Rc<Window>,

    /// What it shares with the other windows. Some of that is here once more, to be at hand.
    shared: Rc<Shared>,
    /// Its number among them.
    id: u64,
    /// What an empty tab says. None if this is not a private window.
    private_note: Option<PageNote>,
    /// What the tab in front says if its page did not open because the sandbox does not work.
    sandbox_note: Option<PageNote>,
    /// What an empty tab shows otherwise. None while no such tab is in front.
    start_page: Option<StartPage>,
    /// The first tab after the welcome, and what it says came of the answers.
    arrival: Option<(TabId, String)>,
    /// What draws its background, from the first empty tab on.
    shore: Option<Shore>,
    /// The number of the colours that the window shows, see `mood`.
    mood: u32,
    /// What pages are told. A mood changes only the browser itself: a site would otherwise see it.
    page_theme: Theme,
    full_screen_note: FullScreenNote,
    /// None while it is turned off, and until the first page has loaded.
    companion: Option<Companion>,

    extensions: Rc<Extensions>,
    /// The buttons of the extensions, in the order of their ids.
    buttons: Vec<ButtonView>,
    /// None for a file that is not a picture.
    button_icons: HashMap<Icon, Option<Arc<Pixmap>>>,
    /// Scripts that every page gets.
    content: Rc<UserContentManager>,
    shortcuts: Vec<Shortcut>,
    /// What came of the files that the user has chosen to add.
    opened_extensions: Arc<Mutex<Vec<Result<Candidate, String>>>>,
    extension_card: Option<Card>,
    /// See [`Extensions::changes`].
    seen_extension_changes: u64,

    ad_blocker: Arc<AdBlocker>,
    list_folders: Folders,

    /// None while measuring, or on a system without a folder for them.
    downloads: Option<Downloads>,
    downloads_view: Option<DownloadsView>,
    /// How many there have been, for noticing new ones.
    last_download: u64,
    download_list: Option<DownloadList>,
    /// The notifications of extensions.
    notices: Notices,

    /// Where the browser keeps its files. None while measuring and in private windows, which
    /// leave nothing behind.
    data: Option<PathBuf>,
    settings: Settings,
    /// All there are, as of the last time that this window came to the front.
    profiles: Vec<Profile>,
    import: Option<ImportDialog>,
    /// For choosing what an extension may record.
    capture_dialog: Option<CaptureDialog>,
    /// When the page's picture last went to a recording.
    last_shot: Option<Instant>,
    /// Cookies from another browser that the engine is still taking in.
    sign_ins: Option<sign_ins::Adding>,
    waker: Waker,
    /// Whether the user has asked to close the window.
    is_closing: bool,

    /// None while measuring.
    bookmarks: Option<Bookmarks>,
    bookmarks_view: BookmarksView,
    /// By the address of the page. None for one that is not a picture.
    bookmark_icons: HashMap<String, Option<Arc<Pixmap>>>,
    /// Whether the page is a bookmark. None if it cannot be one.
    is_bookmarked: Option<bool>,
    /// The story of a page that is to be read, once the page has answered.
    story_answer: Rc<RefCell<Option<reading::Answer>>>,
    book_reader: Option<reading::Reader>,
    /// Folders of bookmarks and what can be done with one, each opened from the one before.
    menus: Vec<Menu<Choice>>,
    editor: Option<Editor>,
    /// What a menu or the editor was opened with.
    panel_from: Option<Target>,
    drag: Option<Drag>,
    drop: Option<DropPlace>,
    /// The folder that was chosen last for a new bookmark.
    last_folder: Option<Place>,

    devtools: Option<Box<devtools::Panel>>,
    pending_inspection: Option<devtools::Inspection>,
    find_bar: Option<FindBar>,
    /// What was looked for the last time.
    last_words: String,
    password_windows: Vec<SignIn>,
    passkeys: Passkeys,
    notice: Option<Notice>,
    /// There if that is about pop-ups.
    pop_up_notice: Option<pop_ups::Shown>,
    /// Shows while something is read aloud, and whether it is below `notice`.
    reading_bar: Option<(reading_aloud::Shown, Notice, bool)>,
    store: extension_store::Store,
    /// Since when it is the one about counting users.
    usage_note: Option<Instant>,
    /// Whether `notice` only says that the key for the files is locked.
    is_note_on_key: bool,
    /// The crash of a page that it is about, by its number.
    crash_notice: Option<u64>,
    /// The one whose notice the user has closed.
    closed_crash_notice: Option<u64>,
    tab_drag: Option<TabDrag>,
    /// The last click on a tab, when and where it was, until a second one makes it a double click.
    tab_press: Option<(TabId, Instant, DevicePoint)>,
    /// None while measuring.
    session: Option<Session>,
    /// Whether the tabs of the last time can still be opened again.
    has_last_session: bool,
    /// Files that the user has chosen to look at.
    chosen_files: Arc<Mutex<Vec<PathBuf>>>,
    saving: Saving,
    /// What is dragged here from another program.
    dropping: Dropping,
    /// Since when the button at the address bar stops or reloads. True is stops.
    stops_since: (bool, Instant),
    /// The folder for downloads that the user has just chosen.
    chosen_folder: Arc<Mutex<Option<PathBuf>>>,

    address: TextField,
    is_address_focused: bool,
    /// What the keys go to of the browser's own, if that is not a text box or a list which has them
    /// by itself.
    focus: Option<Spot>,
    /// Since when Alt has been down with nothing else in between.
    alt_since: Option<Instant>,
    /// Whether the user has changed the address since the bar got the focus.
    is_address_edited: bool,
    /// What the user has typed, also while the bar shows the address of a suggestion.
    typed: String,
    suggestions: Option<Suggestions>,
    /// None while measuring.
    history: Option<Rc<RefCell<History>>>,
    are_bookmarks_indexed: bool,
    /// By host. None for one that has no icon, or that is still being looked for.
    page_icons: HashMap<String, Option<Arc<Pixmap>>>,
    /// How wide the icons are that this window has put in the history, by host.
    kept_icons: HashMap<String, u32>,

    /// The text box on the page that an input method can write in.
    page_input: Option<EmbedderControlId>,
    is_ime_on: bool,
    /// Whether a page is getting text that is not final yet.
    is_composing: bool,

    theme: Theme,
    modifiers: ModifiersState,
    cursor: DevicePoint,
    /// Where the mouse was when it left the window, until it moves in it again.
    left_from: Option<DevicePoint>,
    is_mouse_on_page: bool,
    touching: touching::Touching,
    pressed: Option<Pressed>,
    frame_press: FramePress,
    /// Whether the left button is down in place of the right one, see `meant_button`.
    is_control_click: bool,
    /// The link that the button of the mouse went down on.
    pressed_link: Option<Url>,
    hovered: Option<Target>,
    address_click: Option<AddressClick>,

    requested_at: Instant,
}

impl Browser {
    fn open(
        event_loop: &ActiveEventLoop,
        waker: &Waker,
        options: &Options,
        shared: Option<Rc<Shared>>,
        start: Start,
    ) -> Result<Self, Box<dyn Error>> {
        let is_first = shared.is_none();
        let is_private = private::is_private();
        // Where the browser's files are. A measurement starts out empty, and leaves nothing behind.
        let files = (!options.is_hidden()).then(data_folder).transpose()?;
        if is_first && let Some(files) = &files {
            // As early as possible: what comes next waits for the key.
            sealing::start(files);
        }
        // Before the window, so that a mistake in an extension is reported right away.
        let extensions = match &shared {
            Some(shared) => shared.extensions.clone(),
            // They could keep what they see. As in Chrome, private windows have none.
            None if is_private => Rc::new(load_extensions(&[], false)?),
            None => Rc::new(load_extensions(&options.extensions, !options.is_hidden())?),
        };

        // A private window reads the settings, the bookmarks and the history, but keeps nothing.
        let data = files.clone().filter(|_| !is_private);
        let saved_settings = match &start.from {
            Some(from) => Some(from.settings.clone()),
            None => files.as_deref().and_then(Settings::load),
        };
        let is_first_start = data.is_some() && saved_settings.is_none();
        let settings = saved_settings.unwrap_or_default();
        // Before the window, so that the answer is there when it is needed.
        let system_theme = (is_first).then(|| {
            let follows = settings.appearance.is_none() && !options.is_hidden();
            SystemTheme::new(waker.clone_box(), follows)
        });

        // Wayland does not say which one is the main one, and keeps windows from being too large.
        // A measurement is as large on every screen.
        let screen = (event_loop.primary_monitor())
            .filter(|_| !options.is_hidden())
            .map(|screen| screen.size().to_logical(screen.scale_factor()));
        let mut attributes = winit::window::Window::default_attributes()
            .with_title(NAME)
            .with_inner_size(first_size(settings.window_size, screen))
            // Measuring opens many windows in a row, which must not disturb anyone.
            .with_active(!options.is_hidden() && !options.left_monitor);
        if options.left_monitor && is_first {
            attributes = attributes.with_position(left_monitor_position(event_loop)?);
        }
        if let Some(from) = &start.from {
            if let Some(size) = from.size {
                attributes = attributes.with_inner_size(size);
            }
            if let Some(position) = from.position {
                attributes = attributes.with_position(position);
            }
        }
        let is_maximized = match &start.from {
            Some(from) => from.is_maximized,
            None => {
                let is_first_size = settings.window_size.is_none();
                settings.is_maximized || (is_first_size && screen.is_some_and(is_small))
            }
        };
        // What screen readers talk to has to be there before the window shows. The system's frame
        // should not show for a moment either, so Windows shows the window only once it has ours.
        let has_own_frame = !options.is_hidden() && !settings.system_frame;
        let is_shown_later = has_own_frame && cfg!(windows);
        attributes = attributes.with_visible(false);
        if !is_shown_later {
            attributes = attributes.with_maximized(is_maximized);
        }
        attributes = frame::prepare(attributes, has_own_frame);
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::startup_notify::{
                EventLoopExtStartupNotify, WindowAttributesExtStartupNotify,
            };
            use winit::platform::x11::WindowAttributesExtX11;

            // The name of the desktop entry, also on Wayland. Desktops find the icon with it.
            let name = sanderling::flatpak::id().unwrap_or_else(|| APP_ID.into());
            attributes = attributes.with_name(name.clone(), name);
            // So that the desktop knows which start this window is from.
            if is_first && let Some(token) = event_loop.read_token_from_env() {
                attributes = attributes.with_activation_token(token);
            }
        }
        let window = event_loop.create_window(attributes)?;
        let seen = Some(&window).filter(|_| !options.is_hidden());
        let accessible = Accessible::new(event_loop, seen, waker.clone_box());
        // The frame should not change its colour once the engine is there.
        if let Some(appearance) = settings.appearance {
            window.set_theme(Some(appearance.theme()));
        }
        let text_size = match &shared {
            Some(shared) => shared.text_size.clone(),
            None => Rc::new(TextSize::new(waker.clone_box())),
        };
        text_size.refresh(&window);
        let frame = Frame::new(&window, has_own_frame);
        let first_theme = match settings.appearance {
            Some(appearance) => appearance.theme(),
            None => window.theme().unwrap_or(Theme::Light),
        };
        frame.set_theme(&window, frame_theme(first_theme));
        let window = Rc::new(Window::new(window, frame, text_size.get()));
        window.set_interface_size(settings.interface_size());
        if is_shown_later && is_maximized {
            // Only now, because the frame takes the title bar away from the size that the window
            // goes back to, and cannot do that once it is maximized.
            window.set_maximized(true);
            window.frame.refresh(&window);
        }
        if !options.is_hidden() {
            // With a position, Windows opens it on the main monitor first and then moves it.
            window.set_visible(true);
        }
        let context = Rc::new(
            WindowRenderingContext::new(
                event_loop.display_handle()?,
                window.window_handle()?,
                window.inner_size(),
            )
            .map_err(|error| crate::drawing::Failed(format!("{error:?}")))?,
        );
        context.make_current().map_err(|error| crate::drawing::Failed(format!("{error:?}")))?;
        let strip = Strip::new(context.clone());
        // Linux does not say here which theme it has.
        if has_own_frame && cfg!(not(target_os = "linux")) {
            // Starting the engine takes a moment, in which the window should not be a hole.
            let colors = strip::colors(first_theme);
            let size = window.inner_size();
            let whole = (0, 0, size.width as i32, size.height as i32);
            strip.fill_window(whole, colors.behind_tabs(window.frame.is_clear()));
            context.present();
        }

        // While the engine starts, because there can be many.
        let bookmarks = files.as_ref().map(|files| {
            let path = files.join("bookmarks.json");
            std::thread::spawn(|| Bookmarks::open(path))
        });
        let session = data
            .as_ref()
            .map(|data| Session::open(data.join("sessions")));
        let (session, has_crashed) = match session {
            Some(Ok((session, has_crashed))) => (Some(session), has_crashed),
            Some(Err(error)) => {
                eprintln!("sanderling: the open tabs will not be kept: {error}");
                (None, false)
            }
            None => (None, false),
        };
        let shared = match shared {
            Some(shared) => shared,
            None => {
                // As in Chrome: what is for one session ends with it, unless its tabs come back.
                // That includes an update, a crash, and a session that was ended from outside.
                let is_new_session = options.is_plain()
                    && !has_crashed
                    && !settings.reopen_tabs
                    && options.reopen.is_none();
                if is_new_session {
                    net::saved_cookies::start_new_session();
                }
                start_engine(
                    waker,
                    options,
                    &files,
                    &settings,
                    extensions.clone(),
                    text_size,
                    system_theme.expect("only the first window starts the engine"),
                )?
            }
        };
        let servo = shared.servo.clone();
        let content = shared.content.clone();
        let theme = show_appearance(&settings, &shared.system_theme, &window);
        let area = Rc::new(PageArea::new(context.clone(), window.clone()));
        let tabs = Tabs::new(
            servo.clone(),
            window.clone(),
            area.clone(),
            content.clone(),
            extensions.clone(),
            shared.ad_blocker.clone(),
            shared.notifications.clone(),
            servo_theme(theme),
        );
        crate::mood::turn(settings.mood.unwrap_or(true));
        pop_ups::choose(&tabs, &settings);
        permissions::choose(&tabs, &settings);
        tabs.devtools_wanted.set(settings.devtools_width);
        let id = shared.windows.add(tabs.clone());
        tabs.zoom.set(settings.zoom.unwrap_or(1.0));
        tabs.sleep_after.set(settings.sleep_after());
        if data.is_some() {
            let _ = tabs.ahead.set(shared.ahead.clone());
            if shared.prepares_pages {
                let _ = tabs.next_page.set(NextPage::new());
            }
        }
        let bookmarks = bookmarks.and_then(|bookmarks| bookmarks.join().ok());
        tabs.shows_bookmarks
            .set(bookmarks.as_ref().is_some_and(Bookmarks::shows_bar));
        let requested_at = Instant::now();
        let mut pages = settings.start_pages.iter().filter(|_| is_first).cloned();
        let first = start.url.clone().or_else(|| pages.next());
        let has_address = start.url.is_some();
        let mut reopened = start.reopened;
        if is_first && let Some(file) = &options.reopen {
            reopened = OpenTabs::take(file);
        }
        let has_reopened = reopened.is_some();
        let others = match reopened {
            Some(reopened) => reopened.open(&tabs),
            None if start.is_for_tab => Vec::new(),
            None => {
                tabs.open(first, true);
                Vec::new()
            }
        };
        if !has_address && options.reopen.is_none() {
            pages.for_each(|page| {
                tabs.open(Some(page), false);
            });
        }
        if is_first {
            let sites = servo.site_data_manager();
            extensions.forget_removed(&|id| sites.forget(&Sites::Extension(id.to_owned())));
            let runner = Runner::new(&servo, area.clone());
            shared.proxy_script.replace(Some(runner));
            extensions.start(&servo, area, content.clone(), shared.windows.clone());
            let control = Control::new(servo.clone(), shared.windows.clone(), waker.clone_box());
            extensions.set_page_control(Rc::new(control));
        }

        let context_of_note = context.clone();
        let context_of_full_screen_note = context.clone();
        let mut browser = Self {
            accessible,
            popup: None,
            side_panel: SidePanel::new(context.clone()),
            title: String::new(),
            undrawn_since: None,
            has_drawn: false,
            is_resized: false,
            has_saved_pdf: None,
            overlays: Vec::new(),
            app_links: app_links::AppLinks::default(),
            wanted_model: None,
            focusing: focusing::Focusing::default(),
            leavings: leaving::Leavings::default(),
            capturing: capture::Capturing::new(context.clone()),
            tabs,
            servo,
            strip,
            side: None,
            fonts: Fonts::new(),
            context,
            window,
            id,
            private_note: is_private.then(|| {
                let lines = page_note::PRIVATE_LINES.map(String::from);
                PageNote::new(context_of_note, page_note::PRIVATE, lines)
            }),
            sandbox_note: None,
            start_page: None,
            shore: None,
            mood: 0,
            arrival: None,
            page_theme: theme,
            full_screen_note: FullScreenNote::new(context_of_full_screen_note),
            companion: None,
            shortcuts: extensions.shortcuts(),
            seen_extension_changes: extensions.changes(),
            extensions,
            buttons: Vec::new(),
            button_icons: HashMap::new(),
            content,
            opened_extensions: Arc::default(),
            extension_card: None,
            ad_blocker: shared.ad_blocker.clone(),
            list_folders: shared.list_folders.clone(),
            downloads: shared.downloads.clone(),
            downloads_view: None,
            last_download: 0,
            download_list: None,
            notices: Notices::default(),
            data,
            settings,
            import: None,
            capture_dialog: None,
            last_shot: None,
            sign_ins: None,
            waker: waker.clone(),
            is_closing: false,
            bookmarks,
            bookmarks_view: BookmarksView::default(),
            bookmark_icons: HashMap::new(),
            is_bookmarked: None,
            story_answer: Rc::default(),
            book_reader: None,
            menus: Vec::new(),
            editor: None,
            panel_from: None,
            drag: None,
            drop: None,
            last_folder: None,
            devtools: None,
            pending_inspection: None,
            find_bar: None,
            last_words: String::new(),
            password_windows: Vec::new(),
            passkeys: Passkeys::default(),
            notice: None,
            #[cfg(windows)]
            film: None,
            pop_up_notice: None,
            store: Default::default(),
            reading_bar: None,
            usage_note: None,
            profiles: profiles::all(),
            is_note_on_key: false,
            crash_notice: None,
            closed_crash_notice: None,
            tab_drag: None,
            tab_press: None,
            printing: None,
            session,
            has_last_session: false,
            chosen_files: Arc::default(),
            saving: Saving::default(),
            dropping: Dropping::default(),
            stops_since: (false, requested_at),
            chosen_folder: Arc::default(),
            address: TextField::default(),
            is_address_focused: false,
            focus: None,
            alt_since: None,
            is_address_edited: false,
            typed: String::new(),
            suggestions: None,
            history: shared.history.clone(),
            shared,
            are_bookmarks_indexed: false,
            page_icons: HashMap::new(),
            kept_icons: HashMap::new(),
            page_input: None,
            is_ime_on: false,
            is_composing: false,
            theme,
            modifiers: ModifiersState::empty(),
            cursor: DevicePoint::zero(),
            left_from: None,
            is_mouse_on_page: false,
            touching: Default::default(),
            pressed: None,
            frame_press: FramePress::default(),
            is_control_click: false,
            pressed_link: None,
            hovered: None,
            address_click: None,
            requested_at,
        };
        browser.bookmarks_changed();
        browser.arrange_tabs();
        // Those of downloads from before it has opened are no news.
        browser.show_new_downloads(false);
        if let Some(saved) = start.saved {
            browser.open_saved(saved);
        }
        for other in others {
            let start = Start {
                reopened: Some(other),
                ..browser.start(None, None)
            };
            browser.shared.wish(WindowWish::Window(start));
        }
        if !is_first {
            return Ok(browser);
        }
        #[cfg(windows)]
        if !options.is_hidden() {
            crate::docked::bring_back();
        }
        if has_reopened && let Some(session) = &browser.session {
            // These tabs are open already.
            session.take_last();
        } else if has_crashed || !browser.settings.reopen_tabs {
            browser.open_pinned();
        }
        browser.has_last_session = browser.session.as_ref().is_some_and(Session::has_last);
        if !is_private && sanderling_vault::status() == sanderling_vault::Status::Locked {
            browser.say_locked();
        } else if !is_private && sanderling_vault::has_lost_key() {
            browser.say_key_lost();
        } else if has_crashed && browser.has_last_session {
            browser.offer_session();
        } else if browser.settings.reopen_tabs && browser.has_last_session {
            let asked_for = browser.tabs.id_at(0).filter(|_| has_address);
            browser.reopen_session(browser.settings.start_asleep);
            if let Some(index) = asked_for.and_then(|tab| browser.tabs.index_of(tab)) {
                // What the user has just asked for, such as a link in a mail, stays in front.
                browser.tabs.activate(index);
            }
        }
        if let Some(news) = browser.shared.news.take() {
            // What the user has just asked for, such as a link in a mail, stays in front.
            browser.tabs.open(Some(news), !has_address);
        }
        if is_first_start && !has_address {
            browser.save_settings();
            if welcoming::comes_by_itself() {
                // It offers the import, too.
                browser.show_welcome();
            } else if !import::find().is_empty() {
                browser.show_import();
            }
        }
        Ok(browser)
    }

    fn measurement(
        &self,
        options: &Options,
        loaded_at: Instant,
    ) -> Result<Measurement, Box<dyn Error>> {
        Ok(Measurement {
            url: options.url.as_ref().map(Url::to_string).unwrap_or_default(),
            title: self.tabs.page().and_then(|page| page.page_title()),
            startup_ms: millis(self.requested_at - options.started),
            load_ms: millis(loaded_at - self.requested_at),
            memory: memory::current()?,
        })
    }

    // Drawing

    /// Brings the window up to date with what the pages have done, and with what is new in what all
    /// windows share.
    fn update(&mut self, changes: &Changes) {
        if self.window.set_text_size(self.shared.text_size.get()) {
            self.scale_changed();
        }
        if self.settings.appearance.is_none() {
            let theme = self.shared.system_theme.get(&self.window);
            if theme != self.page_theme {
                self.apply_appearance();
            }
        }
        // Said in another window, or the day is over.
        if crate::mood::number() != self.mood {
            self.follow_mood();
        }
        self.tabs.clean_up();
        self.follow_bookmarks_bar();
        self.update_controls();
        self.update_app_links();
        self.update_leaving();
        self.update_captures();
        self.update_permissions();
        self.update_focus();
        self.update_password_windows();
        self.update_own_key();
        self.update_passkeys();
        self.open_chosen_files();
        self.ask_where_to_save();
        self.take_copied_picture();
        self.update_extensions();
        self.take_chosen_folder();
        for webview in &changes.started_from {
            // Its tab was opened only for a download.
            self.tabs.download_started(*webview);
        }
        if changes.has_new_notices {
            self.update_notices();
        }
        self.update_capture_dialog();
        self.update_from_extensions();
        let is_switched = self.tabs.is_switched.take();
        if changes.has_new_buttons || is_switched {
            self.update_buttons();
        }
        if changes.has_blocked || changes.has_update_news {
            self.tabs.is_changed.set(true);
        }
        self.update_side_panel(is_switched);
        if self.pending_inspection.is_some() {
            self.finish_inspection(is_switched);
        }
        self.tabs.inspector.hear_debugger();
        self.tabs.inspector.hear_network();
        if self.devtools.is_some() {
            self.update_devtools(is_switched);
        }
        if is_switched {
            self.page_input = None;
            self.close_popup();
            self.close_lists();
            self.overlays.iter_mut().for_each(Overlay::hidden);
            self.close_find_bar();
            self.address.set("");
            // An empty tab is for typing an address in.
            let is_empty = self.tabs.url().is_none();
            self.focus_address(is_empty && self.import.is_none());
            self.point();
            self.tabs.is_changed.set(true);
        }
        self.update_crash_notice();
        // While the window is moved, this follows it.
        self.tick_film();
        self.update_protected_note(is_switched);
        self.update_pop_ups(is_switched);
        self.update_store_offer();
        self.update_reading();
        self.update_reading_bar();
        self.update_book_reader();
        if changes.has_new_downloads {
            let is_current = self.shared.windows.current() == self.id;
            self.show_new_downloads(is_current);
        }
        self.update_history(&changes.news);
        self.update_import();
        self.update_bookmark_icons();
        self.update_start_page();
        let stops = self.tabs.can_stop();
        if is_switched {
            // The button is that of another tab.
            self.stops_since = (stops, Instant::now() - TOO_SOON);
        } else if stops != self.stops_since.0 {
            self.stops_since = (stops, Instant::now());
        }
        if self.tabs.is_changed.get() {
            if let Some(session) = &mut self.session {
                session.changed();
            }
            self.update_star();
            if !(self.is_address_focused && self.is_address_edited) {
                self.show_address();
            }
            // Only when it changes, because it is slow on Windows, and this comes by for each
            // piece of work until the window is drawn.
            let kind = match switching::shown(&self.profiles) {
                _ if private::is_private() => " (private)".into(),
                Some(profile) => format!(" ({})", profile.name),
                None => String::new(),
            };
            let title = format!("{} - {NAME}{kind}", self.tabs.title());
            if title != self.title {
                self.window.set_title(&title);
                self.title = title;
            }
            self.window.request_redraw();
        }
    }

    /// Takes in what has changed in the downloads. New ones can open the list.
    fn show_new_downloads(&mut self, can_open: bool) {
        let Some(downloads) = &self.downloads else {
            return;
        };
        let items = downloads.items();
        let running = || items.iter().filter(|item| item.state == State::Running);
        let received: u64 = running().map(|item| item.received).sum();
        let length: Option<u64> = running().map(|item| item.length).sum();
        self.downloads_view = (!items.is_empty()).then(|| DownloadsView {
            is_running: running().next().is_some(),
            progress: length
                .filter(|length| *length > 0)
                .map(|length| received as f64 / length as f64),
        });
        let last = items.last().map_or(0, |item| item.id);
        if last > self.last_download {
            self.last_download = last;
            // Not over something that is being typed.
            if self.editor.is_none() && can_open {
                self.show_downloads();
            }
        } else if self.download_list.is_some() {
            self.fill_download_list();
        }
        self.tabs.is_changed.set(true);
    }

    fn show_downloads(&mut self) {
        if self.downloads.is_none() || self.tabs.is_fullscreen.get() {
            return;
        }
        self.close_popup();
        self.download_list = Some(DownloadList::new(self.context.clone()));
        self.fill_download_list();
        self.window.request_redraw();
    }

    fn fill_download_list(&mut self) {
        let Some(downloads) = &self.downloads else {
            return;
        };
        let items = downloads.items();
        let room = self.toolbar_room();
        let right = self.with_view(|view, _| view.downloads_right().unwrap_or(view.width));
        if let Some(list) = &mut self.download_list {
            list.update(items, right * room.scale, room);
            list.mouse_moved(self.cursor);
        }
    }

    fn click_download_list(&mut self) {
        let (Some(downloads), Some(list)) = (&self.downloads, &self.download_list) else {
            return;
        };
        match list.click(self.cursor) {
            Wish::Nothing => {}
            Wish::Show(path) if files::can_be_added(&path) => {
                self.open_extension(&path);
                self.close_popup();
            }
            Wish::Show(path) => downloads::show_in_folder(&path),
            Wish::Stop(id) => downloads.stop(id),
            Wish::Clear => {
                downloads.clear();
                self.close_popup();
            }
        }
    }

    /// For a page that was opened from outside of this process, where the click was.
    fn allow_one_download(&self, page: Option<&servo::WebView>) {
        if let (Some(downloads), Some(page)) = (&self.downloads, page) {
            downloads.allow_one(page.id());
        }
    }

    fn note_input(&self) {
        self.tabs.last_input.set(Some(Instant::now()));
        self.extensions.note_input(Instant::now());
        if let Some(downloads) = &self.downloads {
            downloads.note_input(self.tabs.page().map(|page| page.id()));
        }
    }

    /// The same for a click or a key that goes to a page.
    fn note_page_input(&self, page: servo::WebViewId) {
        if let Some(downloads) = &self.downloads {
            downloads.note_page_input(page);
        }
    }

    fn update_buttons(&mut self) {
        let size = (strip::ICON * self.window.scale_factor()).round() as u32;
        // They can look different for each tab.
        let current = self.shared.windows.current();
        self.shared.windows.set_current(self.id);
        self.buttons.clear();
        for id in self.extensions.ids() {
            let Some(button) = self.extensions.button(&id) else {
                continue;
            };
            // Some extensions draw a new icon every time.
            if self.button_icons.len() > MOST_ICONS {
                self.button_icons.clear();
            }
            let icon = button.icon.and_then(|icon| {
                self.button_icons
                    .entry(icon)
                    .or_insert_with_key(|icon| {
                        let picture = match icon {
                            Icon::File(path) => picture::from_file(path, size),
                            Icon::Data(text) => picture::from_text(text, size),
                        };
                        picture.map(Arc::new)
                    })
                    .clone()
            });
            self.buttons.push(ButtonView {
                title: button.title,
                icon,
                badge: button.badge,
                badge_color: picture::color(&button.badge_background),
                is_enabled: button.enabled,
            });
        }
        self.shared.windows.set_current(current);
        self.tabs.is_changed.set(true);
    }

    fn draw(&mut self) {
        let has_new_frame = self.tabs.is_frame_ready.take();
        self.undrawn_since = None;
        self.has_drawn = true;
        self.update_popup();
        if let Some(popup) = &self.popup {
            popup.prepare();
        }
        self.prepare_side_panel();
        let page = self.tabs.page();
        if page.is_none()
            && has_new_frame
            && let Some(hidden) = self.tabs.any_page()
        {
            // While an empty tab is in front, the pages behind it have nothing to show. But the engine
            // tells of its frame again and again until somebody paints it, and each time the
            // window would be drawn again.
            hidden.paint();
        }
        // A page that has nothing to show yet draws nothing, and must not leave another page's
        // picture under its own address.
        self.clear();
        if let Some(page) = page {
            page.paint();
        }
        self.show_to_captures();
        if self.tabs.strip_height() > 0 {
            // A minimized window has no size on Windows. When it is back, the strip counts as changed.
            let has_room = self.window.inner_size().width > 0;
            if has_room && self.tabs.is_changed.take() {
                let tabs = self.tabs.views();
                let view = view(
                    &self.window,
                    self.theme,
                    &self.tabs,
                    &tabs,
                    &self.address,
                    self.is_address_focused,
                    self.site_view(),
                    self.shield_view(),
                    self.update_view(),
                    self.focus_view(),
                    self.downloads_view,
                    &self.buttons,
                    switching::shown(&self.profiles),
                    self.bookmarks.as_ref().map(|_| &self.bookmarks_view),
                    self.capturing.sign.as_ref(),
                    self.is_bookmarked,
                    self.drop,
                    self.hovered,
                    self.tab_in_sight(),
                );
                self.strip.draw(&mut self.fonts, &view);
                let scale = view.scale;
                let maximize = view.maximize_area().map(|area| strip::scaled(area, scale));
                self.window.frame.set_maximize_button(maximize);
            }
            self.strip.show();
            self.draw_side();
            self.draw_private_note();
            self.draw_sandbox_note();
            self.draw_start_page();
            self.draw_side_panel();
        }
        if self.devtools.is_some() {
            self.draw_devtools();
        }
        self.draw_companion();
        if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
            overlay.draw(&mut self.fonts, self.theme);
        }
        if let Some(window) = self.shown_password_window() {
            self.password_windows[window].draw(&mut self.fonts, self.theme);
        }
        self.draw_passkey_window();
        if let Some(bar) = &mut self.find_bar {
            bar.draw(&mut self.fonts, self.theme);
        }
        if let Some((_, bar, _)) = &mut self.reading_bar
            && !self.tabs.is_fullscreen.get()
        {
            bar.draw(self.theme);
        }
        if let Some(notice) = &mut self.notice
            && !self.tabs.is_fullscreen.get()
        {
            notice.draw(self.theme);
            if let Some(shown) = &mut self.pop_up_notice {
                shown.drawn();
            }
        } else if let Some(shown) = &mut self.pop_up_notice {
            shown.hidden();
        }
        if let Some(popup) = &self.popup {
            popup.draw();
        }
        if let Some(suggestions) = &mut self.suggestions {
            suggestions.draw(&mut self.fonts, self.theme);
        }
        let room = self.room();
        self.notices.draw(&mut self.fonts, self.theme, room);
        if let Some(list) = &mut self.download_list {
            list.draw(&mut self.fonts, self.theme);
        }
        if let Some(editor) = &mut self.editor {
            editor.draw(&mut self.fonts, self.theme);
        }
        if let Some(printing) = &mut self.printing {
            printing.window.draw(&mut self.fonts, self.theme);
        }
        if self.import.is_none() {
            self.draw_focus();
        }
        for menu in &mut self.menus {
            menu.draw(&mut self.fonts, self.theme);
        }
        if let Some(dialog) = &mut self.import
            && !self.tabs.is_fullscreen.get()
        {
            dialog.draw(self.theme);
            self.draw_focus();
        }
        if let Some(dialog) = &mut self.capture_dialog {
            dialog.draw(&mut self.fonts, self.theme);
        }
        // On top of everything that a page can have shown.
        self.draw_small_capture_sign();
        if let Some(site) = self.tabs.fills_screen() {
            let room = self.room();
            (self.full_screen_note).draw(&site, &mut self.fonts, self.theme, room);
        }
        self.draw_frame();
        self.window.pre_present_notify();
        self.context.present();
        self.accessible.note_picture();
        // On X11 without a driver for the graphics card, the first picture after that still goes into a
        // buffer of the old size, and shows shifted. Pages soon draw another one, but the page of a new
        // tab stayed like that until the mouse moved.
        if std::mem::take(&mut self.is_resized) && cfg!(target_os = "linux") {
            self.window.request_redraw();
        }
    }

    fn draw_private_note(&mut self) {
        let is_empty = self.tabs.page().is_none() && self.tabs.url().is_none();
        let room = self.room();
        if let Some(note) = self.private_note.as_mut().filter(|_| is_empty) {
            note.draw(&mut self.fonts, self.theme, room);
        }
    }

    fn draw_sandbox_note(&mut self) {
        let Some(reason) = self.tabs.no_sandbox() else {
            self.sandbox_note = None;
            return;
        };
        let room = self.room();
        let context = self.context.clone();
        self.sandbox_note
            .get_or_insert_with(|| {
                PageNote::new(context, no_sandbox::HEADING, no_sandbox::lines(&reason))
            })
            .draw(&mut self.fonts, self.theme, room);
    }

    /// Draws if the system has not asked for it in time. Without that, the window would stand still
    /// while the pages' pictures pile up in memory.
    fn draw_if_overdue(&mut self) {
        if !self.tabs.is_frame_ready.get() && !self.tabs.is_changed.get() {
            return;
        }
        let since = *self.undrawn_since.get_or_insert_with(Instant::now);
        if since.elapsed() > LONGEST_UNDRAWN && self.window.is_minimized() != Some(true) {
            self.draw();
        }
    }

    /// Fills the window with the background colour.
    fn clear(&self) {
        if self.context.make_current().is_err() {
            return;
        }
        self.context.prepare_for_rendering();
        let [red, green, blue, _] = strip::colors(self.theme).front.components;
        let gl = self.context.glow_gl_api();
        // SAFETY: the context is current.
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(red, green, blue, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    fn redraw_strip(&self) {
        self.tabs.is_changed.set(true);
        self.window.request_redraw();
    }

    /// Looks at the strip through a function.
    fn with_view<T>(&self, look: impl FnOnce(&View, &Strip) -> T) -> T {
        let tabs = self.tabs.views();
        let view = view(
            &self.window,
            self.theme,
            &self.tabs,
            &tabs,
            &self.address,
            self.is_address_focused,
            self.site_view(),
            self.shield_view(),
            self.update_view(),
                    self.focus_view(),
            self.downloads_view,
            &self.buttons,
            switching::shown(&self.profiles),
            self.bookmarks.as_ref().map(|_| &self.bookmarks_view),
            self.capturing.sign.as_ref(),
            self.is_bookmarked,
            self.drop,
            self.hovered,
            self.tab_in_sight(),
        );
        look(&view, &self.strip)
    }

    // What pages ask for

    fn update_controls(&mut self) {
        for (webview, control) in self.tabs.controls.take() {
            let is_in_panel = self.tabs.panel_page.get() == Some(webview);
            let is_active =
                is_in_panel || self.tabs.page().is_some_and(|page| page.id() == webview);
            let room = match is_in_panel {
                true => self.panel_room(),
                false => self.room(),
            };
            if let EmbedderControl::InputMethod(input) = &control {
                if is_active {
                    self.page_input = Some(input.id());
                    let place = input.position();
                    let left = place.min.x + room.left as i32;
                    let top = place.min.y + room.top as i32;
                    self.window.set_ime_cursor_area(
                        PhysicalPosition::new(left, top),
                        PhysicalSize::new(place.width(), place.height()),
                    );
                }
                continue;
            }
            if let EmbedderControl::FilePicker(picker) = control {
                // Dropping it tells the page that nothing was chosen.
                if is_active {
                    files::choose(&self.window, picker, self.waker.clone_box());
                }
                continue;
            }
            let is_dialog = matches!(control, EmbedderControl::SimpleDialog(_));
            if !is_active && !is_dialog {
                continue;
            }
            let entries = match &control {
                EmbedderControl::ContextMenu(menu) if !is_in_panel => self.extensions.menu(menu.element_info()),
                _ => Vec::new(),
            };
            let site = match is_in_panel {
                true => self.side_panel.name().to_owned(),
                false => self.tabs.site(webview),
            };
            if matches!(control, EmbedderControl::ContextMenu(_)) {
                making::offer(!is_in_panel && self.can_make_models());
            }
            let overlay = Overlay::new(
                webview,
                &site,
                control,
                entries,
                !is_in_panel,
                self.context.clone(),
                &mut self.fonts,
                room,
            );
            if overlay.as_ref().is_some_and(|overlay| overlay.is_dialog() || overlay.is_color()) {
                // It is what the keys are for now.
                self.focus = None;
            }
            self.overlays.extend(overlay);
            self.window.request_redraw();
        }
        for (page, accepts, text) in self.tabs.dialog_answers.take() {
            let is_it = |overlay: &&mut Overlay| overlay.page == Some(page) && overlay.is_dialog();
            if let Some(overlay) = self.overlays.iter_mut().find(is_it) {
                overlay.answer_dialog(accepts, text.as_deref());
                if accepts {
                    let text = text.unwrap_or_default();
                    self.tabs.accepted_dialogs.borrow_mut().insert(page, text);
                }
            }
            self.overlays.retain(|overlay| !overlay.is_closed());
            self.window.request_redraw();
        }
        for id in self.tabs.hidden_controls.take() {
            if self.page_input == Some(id) {
                self.page_input = None;
            }
            self.overlays.retain(|overlay| !overlay.is(id));
            self.window.request_redraw();
        }
        let panel = self.tabs.panel_page.get();
        self.overlays
            .retain(|overlay| match overlay.page {
                Some(page) => self.tabs.has(page) || Some(page) == panel,
                None => self.tabs.page().is_none(),
            });
        let has_dialog = |page: &servo::WebViewId| {
            let mut overlays = self.overlays.iter();
            overlays.any(|overlay| overlay.page == Some(*page) && overlay.is_dialog())
        };
        self.tabs.dialogs.borrow_mut().retain(|page, _| has_dialog(page));
        self.update_ime();
    }

    /// The part of the window for the page. Its width is where that ends.
    fn room(&self) -> Room {
        let mut room = self.window_room();
        room.width -= f64::from(self.tabs.panel_width());
        room
    }

    /// The same with the side panel, for what belongs to the bar at the top.
    fn window_room(&self) -> Room {
        let size = self.window.inner_size();
        Room {
            width: f64::from(size.width),
            height: f64::from(size.height),
            left: f64::from(self.tabs.side_width()),
            top: f64::from(self.tabs.strip_height()),
            scale: self.window.scale_factor(),
        }
    }

    /// Does what follows from a click or a key on the overlay that shows.
    fn use_overlay(&mut self, act: impl FnOnce(&mut Overlay) -> Outcome) {
        let Some(overlay) = overlay(&mut self.overlays, &self.tabs) else {
            return;
        };
        let is_select = overlay.is_select();
        let outcome = act(overlay);
        if !matches!(outcome, Outcome::Stays) {
            if is_select {
                // Some of these open a page in a new tab.
                self.tabs.note_action();
            }
            self.overlays.retain(|overlay| !overlay.is_closed());
        }
        match outcome {
            Outcome::Inspect(point) => self.inspect_at(point),
            Outcome::Open(url) => {
                self.tabs.open(Some(url), false);
            }
            Outcome::AddWord(word) => {
                if spelling::add(&word) {
                    self.servo.spelling_changed();
                    self.shared.are_settings_stale.set(true);
                }
            }
            Outcome::ReadAloud(text) => self.read_aloud(&text),
            Outcome::Search(url) => {
                self.tabs.open_new(Some(url), true);
            }
            Outcome::MakeModel(page, words) => self.make_model(page, words),
            Outcome::OpenWindow(url, is_private) => self.open_window(Some(url), is_private),
            Outcome::Copy(url) => copy(&address::for_copying(&url)),
            Outcome::SaveLink(page, url) => self.save_file(url, SavedFrom::Link, page),
            Outcome::SaveFile(page, url, from) => self.save_file(url, SavedFrom::Page(from), page),
            Outcome::CopyPicture(page, url, from) => self.copy_picture(url, from, page),
            Outcome::SavePage => self.save_page(),
            Outcome::Extension(click) => self.extensions.menu_clicked(
                click.page,
                &click.extension_id,
                &click.item,
                &click.info,
            ),
            Outcome::OpenApp(url) => self.open_app(url),
            Outcome::Consent(page, consent, chosen) => {
                self.capture_answered(page, consent, &chosen);
            }
            Outcome::Permit(page, kind, consent) => self.permission_answered(page, kind, consent),
            Outcome::Grant(grant) => self.grant(grant),
            Outcome::Focus(page, answer) => self.focus_answered(page, answer),
            Outcome::Leave(number, leaves) => self.leaving_answered(number, leaves),
            Outcome::Share(page, chosen) => self.screen_chosen(page, chosen),
            // It can be a question that the user did not want to allow.
            Outcome::Closed => self.wanted_model = None,
            Outcome::Stays => {}
        }
        self.window.request_redraw();
    }

    /// Closes everything but messages, which wait for an answer.
    fn close_lists(&mut self) {
        for overlay in &mut self.overlays {
            if !overlay.is_dialog() {
                overlay.dismiss();
            }
        }
        self.overlays.retain(|overlay| !overlay.is_closed());
    }

    /// The screen has another number of pixels to an inch, or the user wants text in another size.
    fn scale_changed(&mut self) {
        self.tabs.set_scale(self.window.page_scale());
        self.side_panel.set_scale(self.window.page_scale());
        self.button_icons.clear();
        self.page_icons.clear();
        // Asks for its icons again, in the new size.
        self.start_page = None;
        self.update_buttons();
        self.bookmarks_changed();
        self.resized();
    }

    fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        // What is open now was drawn in the old colours.
        self.overlays.iter_mut().for_each(Overlay::theme_changed);
        self.password_windows
            .iter_mut()
            .for_each(SignIn::theme_changed);
        if let Some(window) = self.passkey_window() {
            window.theme_changed();
        }
        self.menus.iter_mut().for_each(Menu::theme_changed);
        if let Some(bar) = &mut self.find_bar {
            bar.theme_changed();
        }
        if let Some(notice) = &mut self.notice {
            notice.theme_changed();
        }
        if let Some((_, bar, _)) = &mut self.reading_bar {
            bar.theme_changed();
        }
        if let Some(suggestions) = &mut self.suggestions {
            suggestions.theme_changed();
        }
        if let Some(list) = &mut self.download_list {
            list.theme_changed();
        }
        if let Some(editor) = &mut self.editor {
            editor.theme_changed();
        }
        if let Some(dialog) = &mut self.import {
            dialog.theme_changed();
        }
        if let Some(dialog) = &mut self.capture_dialog {
            dialog.theme_changed();
        }
        if let Some(printing) = &mut self.printing {
            printing.window.theme_changed();
        }
        self.window.request_redraw();
    }

    /// Call this when the window has another size.
    fn resized(&mut self) {
        self.is_resized = true;
        self.frame_changed();
        self.window.note_size();
        self.close_popup();
        self.close_lists();
        self.arrange_side();
        self.page_area_changed();
    }

    /// Fits everything to the part of the window that is left for the page.
    fn page_area_changed(&mut self) {
        self.tabs.resize();
        let room = self.room();
        let panel = (self.tabs.panel_page.get()).map(|page| (page, self.panel_room()));
        for overlay in &mut self.overlays {
            match panel {
                Some((page, room)) if Some(page) == overlay.page => overlay.center(room),
                _ => overlay.center(room),
            }
        }
        for window in &mut self.password_windows {
            window.center(room);
        }
        self.arrange_passkey_window();
        if let Some(bar) = &mut self.find_bar {
            bar.arrange(room);
        }
        if let Some(notice) = &mut self.notice {
            notice.arrange(room);
        }
        self.arrange_reading_bar();
        if let Some(dialog) = &mut self.import {
            dialog.arrange(&mut self.fonts, room);
        }
        if let Some(dialog) = &mut self.capture_dialog {
            dialog.arrange(&mut self.fonts, room);
        }
        if let Some(printing) = &mut self.printing {
            printing.window.arrange(room);
        }
    }

    fn overlay_key(&mut self, event: &KeyEvent) {
        let modifiers = self.modifiers;
        if self.go_to_consent(event) {
            return;
        }
        self.use_overlay(|overlay| {
            let is_list = !overlay.is_dialog() && !overlay.is_color();
            match &event.logical_key {
                Key::Named(NamedKey::Enter) => return overlay.accept(),
                Key::Named(NamedKey::Escape) => return overlay.dismiss(),
                Key::Named(NamedKey::ArrowDown) => overlay.step(true),
                Key::Named(NamedKey::ArrowUp) => overlay.step(false),
                Key::Named(NamedKey::Space) if is_list => return overlay.accept(),
                Key::Named(NamedKey::Home) if is_list => overlay.step_to_end(false),
                Key::Named(NamedKey::End) if is_list => overlay.step_to_end(true),
                Key::Named(NamedKey::PageDown) if is_list => overlay.step_page(true),
                Key::Named(NamedKey::PageUp) if is_list => overlay.step_page(false),
                key => {
                    if let Some(field) = overlay.field() {
                        edit(field, event, modifiers);
                        overlay.typed();
                    } else if let Key::Character(letter) = key {
                        overlay.step_to(letter);
                    }
                }
            }
            Outcome::Stays
        });
    }

    fn update_ime(&mut self) {
        self.update_answering();
        let is_wanted = self.is_address_focused
            || self.page_input.is_some()
            || self.editor.is_some()
            || self.devtools_focused()
            || self.is_finding()
            || self.is_answering()
            || self.shown_password_window().is_some()
            || self.shown_passkey_window().is_some_and(|window| window.has_field());
        if self.is_ime_on != is_wanted {
            self.is_ime_on = is_wanted;
            self.window.set_ime_allowed(is_wanted);
        }
    }

    // Popups of extensions

    /// Opens or closes a popup, if that has been asked for.
    fn update_popup(&mut self) {
        let extension = self.tabs.popup_wanted.take();
        if let Some(extension) = extension {
            self.click_extension(&extension);
        }
        if self.popup.as_ref().is_some_and(Popup::is_closed) {
            self.close_popup();
        }
    }

    fn click_extension(&mut self, id: &str) {
        self.close_popup();
        if let Some(url) = self.extensions.click(id) {
            self.show_popup(id, url);
        }
        // The click can also be for that.
        self.update_side_panel(false);
    }

    fn show_popup(&mut self, extension_id: &str, url: Url) {
        self.close_popup();
        let index = self
            .extensions
            .ids()
            .iter()
            .position(|id| id == extension_id);
        let scale = self.window.scale_factor();
        let right = self.with_view(|view, _| {
            index
                .and_then(|index| view.extension_right(index))
                .unwrap_or(view.width)
        });
        let corner = ((right * scale) as i32, self.tabs.toolbar_height() as i32);
        self.popup = Some(Popup::open(
            &self.servo,
            self.window.clone(),
            self.context.clone(),
            self.content.clone(),
            self.extensions.clone(),
            url,
            corner,
        ));
        if let Some(popup) = &self.popup {
            popup.set_theme(servo_theme(self.page_theme));
        }
        self.tabs.is_popup_open.set(true);
    }

    /// Closes an extension's popup, the list of downloads, menus and the editor, which keeps what
    /// was typed. Returns whether there was one.
    fn close_popup(&mut self) -> bool {
        self.tabs.is_popup_open.set(false);
        let has_suggestions = self.close_suggestions();
        let popup = self.popup.take();
        let list = self.download_list.take();
        let editor = self.editor.take();
        let was_open = has_suggestions
            || popup.is_some()
            || list.is_some()
            || editor.is_some()
            || !self.menus.is_empty();
        self.menus.clear();
        self.panel_from = None;
        if let Some(editor) = editor {
            self.apply_editor(editor);
        }
        if was_open {
            self.window.request_redraw();
        }
        was_open
    }

    // The address bar

    /// Shows where the active tab is.
    fn show_address(&mut self) {
        let url = self.tabs.shown_url();
        let text = match url {
            Some(url) if self.is_address_focused => url.to_string(),
            Some(url) => address::short(&url),
            None => String::new(),
        };
        if self.address.text() != text {
            self.address.set(&text);
            if self.is_address_focused {
                self.address.select_all();
            }
        }
    }

    /// Takes the keys away from the address bar, without giving them to the page.
    fn leave_address(&mut self) {
        self.is_address_focused = false;
        self.is_address_edited = false;
        self.suggestions = None;
        self.show_address();
        self.address.compose("");
        self.redraw_strip();
    }

    /// Moves the focus to the address bar or to the page.
    fn focus_address(&mut self, focus: bool) {
        if focus {
            self.blur_dock();
        }
        self.side_panel.set_focused(false);
        self.focus = None;
        self.is_address_focused = focus;
        self.is_address_edited = false;
        self.suggestions = None;
        self.show_address();
        if focus {
            // Before the first letter, which should not have to wait for it.
            self.index_bookmarks();
            self.address.select_all();
            let scale = self.window.scale_factor();
            let area = self.with_view(|view, _| strip::scaled(view.address_area(), scale));
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(area.x0, area.y0),
                PhysicalSize::new(area.width(), area.height()),
            );
        } else {
            self.address.compose("");
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(!focus);
        }
        self.update_ime();
        self.redraw_strip();
    }

    fn open_typed(&mut self, in_new_tab: bool) {
        let chosen = self.suggestions.as_ref().and_then(Suggestions::chosen);
        if let Some(chosen) = chosen.map(|(index, _)| index)
            && self.open_suggestion(chosen, in_new_tab, true)
        {
            return;
        }
        if let Some(url) = address::parse(self.address.text()) {
            self.go(url, in_new_tab, true);
        }
    }

    fn type_address(&mut self, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => return self.open_typed(self.modifiers.alt_key()),
            // One press brings back what was typed if a suggestion has taken its place, the next
            // the address of the page, and the last leaves the bar.
            Key::Named(NamedKey::Escape) => {
                let was_listed = self.suggestions.is_some();
                let before = self.address.typed().to_owned();
                self.close_suggestions();
                let is_typed_back = self.address.text() == self.typed && before != self.typed;
                if was_listed && is_typed_back && !self.typed.is_empty() {
                    return;
                }
                return self.focus_address(was_listed || self.is_address_edited);
            }
            Key::Named(key @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) => {
                return self.step_suggestion(*key == NamedKey::ArrowDown);
            }
            Key::Named(NamedKey::Tab) if self.suggestions.is_some() => {
                return self.step_suggestion(!self.modifiers.shift_key());
            }
            Key::Named(NamedKey::Tab) => {
                let forward = !self.modifiers.shift_key();
                return self.step_out(Spot::Bar(Target::Address), forward, event);
            }
            Key::Named(NamedKey::Delete)
                if self.modifiers == ModifiersState::SHIFT && self.forget_suggestion() =>
            {
                return;
            }
            Key::Named(NamedKey::ContextMenu) => {
                self.open_address_menu(None);
                return self.choose_first();
            }
            Key::Named(NamedKey::F10) if self.modifiers.shift_key() => {
                self.open_address_menu(None);
                return self.choose_first();
            }
            _ => {}
        }
        if edit(&mut self.address, event, self.modifiers) {
            self.is_address_edited = true;
            let is_letter = event.text.is_some()
                && !matches!(
                    event.logical_key,
                    Key::Named(NamedKey::Backspace | NamedKey::Delete)
                )
                && keys::types_letters(self.modifiers);
            self.suggest(is_letter);
        }
        self.redraw_strip();
    }

    // The mouse

    /// What is under the mouse on the strip or the list at the side, if the mouse is there.
    fn target(&self) -> Option<Target> {
        let on_side = self.side_target();
        if on_side.is_some() {
            return on_side;
        }
        if self.cursor.y >= self.tabs.strip_height() as f32 || self.cursor.y < 0.0 {
            return None;
        }
        let scale = self.window.scale_factor();
        let (x, y) = (
            f64::from(self.cursor.x) / scale,
            f64::from(self.cursor.y) / scale,
        );
        self.with_view(|view, _| view.at(x, y))
    }

    fn mouse_moved(&mut self, position: PhysicalPosition<f64>) {
        self.cursor = DevicePoint::new(position.x as f32, position.y as f32);
        self.left_from = None;
        if self.drag_frame() {
            return;
        }
        if self.pressed == Some(Pressed::Address) {
            return self.drag_address();
        }
        if self.drag_side_edge() || self.drag_panel_edge() || self.drag_dock_edge() {
            return;
        }
        self.drag_bookmark();
        self.drag_tab();
        self.point();
    }

    /// Tells whatever is under the mouse that it is there.
    fn point(&mut self) {
        let on_popup = self
            .popup
            .as_ref()
            .and_then(|popup| popup.point(self.cursor));
        self.point_at_side();
        self.point_at_dock();
        let is_on_strip = !self.is_on_page_area();
        let mut is_on_list = self.point_at_panels() || self.notices.contains(self.cursor) || self.on_devtools() || self.picking_element() && !is_on_strip;
        if let Some(list) = &mut self.download_list {
            is_on_list |= list.contains(self.cursor);
            if list.mouse_moved(self.cursor) {
                self.window.request_redraw();
            }
        }
        if let Some(suggestions) = &mut self.suggestions {
            is_on_list |= suggestions.contains(self.cursor);
            if suggestions.mouse_moved(self.cursor) {
                self.window.request_redraw();
            }
        }
        if let Some(dialog) = &mut self.import
            && dialog.mouse_moved(self.cursor)
        {
            self.window.request_redraw();
        }
        if let Some(dialog) = &mut self.capture_dialog
            && dialog.mouse_moved(self.cursor)
        {
            self.window.request_redraw();
        }
        if let Some(printing) = &mut self.printing
            && printing.window.mouse_moved(self.cursor)
        {
            self.window.request_redraw();
        }
        if let Some(bar) = &mut self.find_bar {
            is_on_list |= bar.contains(self.cursor);
            if bar.mouse_moved(self.cursor) {
                self.window.request_redraw();
            }
        }
        if let Some(notice) = &self.notice {
            is_on_list |= notice.contains(self.cursor) && !self.tabs.is_fullscreen.get();
        }
        let is_on_companion = !is_on_list && self.is_on_companion();
        is_on_list |= is_on_companion;
        is_on_list |= self.shown_reading_bar().is_some_and(|(_, bar, _)| bar.contains(self.cursor));
        let is_on_panel = !is_on_list && self.panel_part().is_some();
        is_on_list |= is_on_panel;
        let cursor = self.cursor;
        let has_password_window =
            self.shown_password_window().is_some() || self.shown_passkey_window().is_some();
        if self.passkey_window().is_some_and(|window| window.mouse_moved(cursor)) {
            self.window.request_redraw();
        }
        let overlay = overlay(&mut self.overlays, &self.tabs);
        // Nothing else on the page works while a list or a message is open.
        let is_covered = overlay.is_some()
            || self.import.is_some()
            || self.capture_dialog.is_some()
            || self.printing.is_some()
            || has_password_window;
        if overlay.is_some_and(|overlay| overlay.mouse_moved(self.cursor)) {
            self.window.request_redraw();
        }
        let edge = self.window_edge().filter(|_| self.pressed.is_none());
        let is_on_page = match self.pressed {
            Some(pressed) => pressed == Pressed::Page,
            None => edge.is_none() && on_popup.is_none() && !is_on_strip && !is_on_list && !is_covered,
        };
        self.point_at_start_page(is_on_page);
        let is_panel_free = is_on_panel
            && self.pressed.is_none()
            && edge.is_none()
            && on_popup.is_none()
            && !is_covered;
        let hovered = match self.pressed {
            None if on_popup.is_none() && !is_on_list && edge.is_none() => {
                // While a button for the window is held, the others do not light up.
                let held = self.frame_press.held();
                self.target().filter(|target| held.is_none_or(|held| held == *target))
            }
            _ => None,
        };
        let has_panel = self.pressed == Some(Pressed::Panel);
        if hovered != self.hovered {
            self.hovered = hovered;
            self.redraw_strip();
        }
        let on_screen = on_screen::point(&self.window, self.cursor);
        self.point_at_side_panel(is_panel_free, has_panel, on_screen);
        if let (Some(popup), Some(point)) = (&self.popup, on_popup) {
            popup.notify_input_event(InputEvent::MouseMove(
                MouseMoveEvent::new(point.into()).on_screen(on_screen),
            ));
        }
        if let Some(page) = self.tabs.page() {
            if is_on_page {
                let point = self.tabs.on_page(self.cursor);
                if let Some(next) = self.tabs.next_page.get() {
                    let scale = self.window.scale_factor() as f32;
                    next.moved(point.x / scale, point.y / scale);
                }
                // A page makes its own mouse events out of a tap.
                if !self.touching.is_for_page() {
                    page.notify_input_event(InputEvent::MouseMove(
                        MouseMoveEvent::new(point.into()).on_screen(on_screen),
                    ));
                }
            } else if self.is_mouse_on_page {
                page.notify_input_event(InputEvent::MouseLeftViewport(
                    MouseLeftViewportEvent::default(),
                ));
            }
        }
        if is_on_page {
            if !self.is_mouse_on_page {
                let cursor = self.tabs.page().map(|page| page.cursor());
                self.tabs.show_cursor(cursor.unwrap_or_default());
            }
        } else if !self.side_panel.has_mouse() {
            self.window.set_cursor_visible(true);
            self.window.set_cursor(match hovered {
                _ if edge.is_some() => edge.map_or(CursorIcon::Default, CursorIcon::from),
                _ if is_panel_free && self.panel_part() == Some(Part::Edge) => CursorIcon::EwResize,
                _ if self.is_on_dock_edge() => CursorIcon::EwResize,
                Some(Target::Address) => CursorIcon::Text,
                Some(Target::SideEdge) => CursorIcon::EwResize,
                None if self.picking_element() && !self.on_devtools() => CursorIcon::Crosshair,
                None if self.start_page.as_ref().is_some_and(StartPage::is_dragging) => CursorIcon::Grabbing,
                None if self.is_on_text() => CursorIcon::Text,
                None if is_on_companion && !is_covered => CursorIcon::Pointer,
                _ => CursorIcon::Default,
            });
        }
        self.is_mouse_on_page = is_on_page;
    }

    /// Whether the mouse is on a text box of the browser's own windows.
    fn is_on_text(&self) -> bool {
        let is_on_editor =
            (self.editor.as_ref()).is_some_and(|editor| editor.is_on_text(self.cursor));
        let is_on_find_bar =
            (self.find_bar.as_ref()).is_some_and(|bar| bar.is_on_text(self.cursor));
        let is_on_password_window = self
            .shown_password_window()
            .is_some_and(|index| self.password_windows[index].is_on_text(self.cursor))
            || (self.shown_passkey_window()).is_some_and(|window| window.is_on_text(self.cursor));
        let is_on_answer = self.start_page.as_ref().is_some_and(StartPage::is_on_text);
        self.menus.is_empty()
            && (is_on_editor || is_on_find_bar || is_on_password_window || is_on_answer)
    }

    fn mouse_left(&mut self) {
        if self.pressed.is_none() && !on_screen::is_mouse_above(&self.window) {
            self.left_from.get_or_insert(self.cursor);
            // Outside of everything.
            self.cursor = DevicePoint::new(-1.0, -1.0);
            self.point();
        }
    }

    /// Windows can say that the mouse has left when something else was only above the window for a
    /// moment. A button or the wheel shows that it is still there, also if it has not moved since.
    fn mouse_is_back(&mut self) {
        if let Some(place) = self.left_from.take() {
            self.cursor = place;
            self.point();
        }
    }

    fn mouse_button(&mut self, state: ElementState, button: MouseButton) {
        self.alt_since = None;
        let is_down = state == ElementState::Pressed;
        let focus = self.focus.filter(|_| is_down);
        let has_left = focus.is_some() && self.is_on_page_area();
        if has_left {
            // Before the page hears of the click.
            self.leave_focus();
        }
        self.use_mouse_button(state, button);
        // Only now, as a tab that has the keys can be elsewhere without them. If it was before, the
        // click has given them back, as in the text box of the start page.
        if !has_left && self.focus.is_some() && self.focus == focus {
            self.leave_focus();
        }
    }

    /// The mouse was used, so the ring goes away and the keys go where they go without it.
    fn leave_focus(&mut self) {
        self.focus = None;
        if let Some(page) = self.tabs.page() {
            page.set_focused(self.has_page_focus());
        }
        self.redraw_strip();
    }

    /// Whether the page is what has the keys, as far as the rest of the window goes.
    fn has_page_focus(&self) -> bool {
        !self.is_address_focused
            && self.focus.is_none()
            && !self.is_finding()
            && !self.side_panel.is_focused()
            && !self.has_devtools_focus()
            && self.printing.is_none()
    }

    fn use_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        self.note_input();
        if self.click_frame(state, button) {
            return;
        }
        let on_popup = self
            .popup
            .as_ref()
            .and_then(|popup| popup.point(self.cursor));
        let is_down = state == ElementState::Pressed;
        if !is_down
            && button == MouseButton::Left
            && let Some(drag) = self.drag.take()
        {
            self.pressed = None;
            self.release_bookmark(drag);
            return self.point();
        }
        if is_down
            && self.is_on_page_area()
            && let Some(dialog) = &mut self.capture_dialog
        {
            self.pressed = Some(Pressed::List);
            if button == MouseButton::Left {
                let wish = dialog.click(self.cursor);
                self.use_capture_dialog(wish);
            }
            return;
        }
        if is_down && (self.press_on_notices() || self.press_on_suggestions(button)) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if !is_down && button == MouseButton::Left {
            self.release_tab();
            self.release_side_edge();
            self.release_panel_edge();
            self.release_dock();
            if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
                overlay.release();
            }
        }
        if is_down && self.press_on_panels(button) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if is_down && self.popup.is_some() && on_popup.is_none() {
            // As in other browsers, this click is only for closing it.
            self.close_popup();
            return;
        }
        if is_down && let Some(list) = &self.download_list {
            if list.contains(self.cursor) {
                self.pressed = Some(Pressed::List);
                if button == MouseButton::Left {
                    self.click_download_list();
                }
                return;
            }
            // It may have opened by itself, so unlike above, this click counts.
            self.close_popup();
            if self.target() == Some(Target::Downloads) {
                return;
            }
        }
        if is_down && on_popup.is_none() && (self.press_on_notice(button) || self.press_on_reading_bar(button) || self.press_on_find_bar()) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if is_down && on_popup.is_none() && self.press_devtools(button) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if self.press_on_printing(is_down, button) {
            if !is_down {
                return self.release();
            }
            self.pressed = Some(Pressed::List);
            return;
        }
        let is_on_page_area = self.is_on_page_area();
        if self.import.is_some() && is_on_page_area
        {
            if !is_down {
                return self.release();
            }
            self.pressed = Some(Pressed::List);
            if button == MouseButton::Left {
                self.click_import();
            }
            return;
        }
        if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
            let is_on_overlay = overlay.contains(self.cursor);
            let is_on_page = self.is_on_page_area();
            if is_on_overlay || is_on_page {
                let cursor = self.cursor;
                if is_down {
                    self.use_overlay(|overlay| {
                        if is_on_overlay {
                            overlay.click(cursor)
                        } else if overlay.is_dialog() {
                            Outcome::Stays
                        } else {
                            overlay.dismiss()
                        }
                    });
                } else {
                    self.release();
                }
                return;
            }
            if is_down {
                self.close_lists();
            }
        }
        if self.shown_password_window().is_some() && on_popup.is_none() && self.is_on_page_area() {
            if !is_down {
                return self.release();
            }
            self.pressed = Some(Pressed::List);
            if button == MouseButton::Left {
                self.press_on_password_window();
            }
            return;
        }
        if self.shown_passkey_window().is_some() && on_popup.is_none() && self.is_on_page_area() {
            if !is_down {
                return self.release();
            }
            self.pressed = Some(Pressed::List);
            if button == MouseButton::Left {
                self.press_on_passkey_window();
            }
            return;
        }
        match button {
            MouseButton::Back if is_down => return self.back(),
            MouseButton::Forward if is_down => return self.forward(),
            MouseButton::Back | MouseButton::Forward => return,
            _ => {}
        }
        if is_down && on_popup.is_none() && self.press_on_companion(button) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if is_down && on_popup.is_none() && self.press_on_panel_frame(button) {
            self.pressed = Some(Pressed::List);
            return;
        }
        if is_down && self.pressed.is_none() {
            self.pressed = Some(if on_popup.is_some() {
                Pressed::Popup
            } else if self.panel_part().is_some() {
                Pressed::Panel
            } else if self.is_on_page_area() {
                Pressed::Page
            } else if button == MouseButton::Left && self.target() == Some(Target::Address) {
                Pressed::Address
            } else {
                Pressed::Strip
            });
        }
        let pressed = self.pressed;
        if !is_down {
            self.pressed = None;
        }
        let action = if is_down {
            MouseButtonAction::Down
        } else {
            MouseButtonAction::Up
        };
        let on_screen = on_screen::point(&self.window, self.cursor);
        let event = |point: DevicePoint| {
            let button = keys::mouse_button(button);
            let event = MouseButtonEvent::new(action, button, point.into());
            InputEvent::MouseButton(event.on_screen(on_screen))
        };
        if is_down && pressed == Some(Pressed::Page) && self.side_panel.is_focused() {
            self.focus_panel(false);
        }
        match pressed {
            Some(Pressed::Panel) => {
                if is_down {
                    self.focus_panel(true);
                }
                if let Some(panel) = self.side_panel.page_id() {
                    self.note_page_input(panel);
                }
                self.send_to_panel(event);
            }
            Some(Pressed::Page) if self.start_page.is_some() => {
                if is_down {
                    self.click_start_page(button);
                } else if button == MouseButton::Left {
                    self.release_start_page();
                }
            }
            Some(Pressed::Page) => {
                if is_down && self.is_address_focused && self.tabs.page().is_some() {
                    self.focus_address(false);
                }
                if is_down {
                    self.pressed_link = self.tabs.link.borrow().clone();
                }
                if is_down && let Some(link) = &*self.tabs.link.borrow() {
                    // The page follows the link only when the button comes up.
                    preconnect(link);
                }
                if !is_down
                    && button == MouseButton::Left
                    && !keys::has_command(self.modifiers)
                    && !self.modifiers.shift_key()
                    && let Some(link) = self.pressed_link.take()
                    && Some(&link) == self.tabs.link.borrow().as_ref()
                {
                    self.tabs.note_click(&link);
                    if let Some(next) = self.tabs.next_page.get() {
                        next.released();
                    }
                }
                if !self.touching.is_for_page() {
                    self.click_page(state, button, event(self.tabs.on_page(self.cursor)));
                }
            }
            Some(Pressed::Popup) => {
                if let (Some(popup), Some(point)) = (&self.popup, on_popup) {
                    self.note_page_input(popup.id());
                    popup.notify_input_event(event(point));
                }
            }
            Some(Pressed::Address | Pressed::Strip) if is_down => self.click(button),
            _ => {}
        }
        if !is_down {
            self.point();
        }
    }

    /// On a Mac, a click with Ctrl is a right click.
    fn meant_button(&mut self, state: ElementState, button: MouseButton) -> MouseButton {
        if !cfg!(target_os = "macos") || button != MouseButton::Left {
            return button;
        }
        if state == ElementState::Pressed {
            self.is_control_click = self.modifiers.control_key();
        }
        if self.is_control_click {
            MouseButton::Right
        } else {
            button
        }
    }

    /// Tells the page that a button is up which it knows to be down, when a list has opened in
    /// between.
    fn release(&mut self) {
        self.cancel_touches();
        let pressed = self.pressed.take();
        if pressed == Some(Pressed::Panel) {
            self.side_panel.mouse_left();
        }
        if pressed == Some(Pressed::Page)
            && let Some(page) = self.tabs.page()
        {
            page.notify_input_event(InputEvent::MouseLeftViewport(
                MouseLeftViewportEvent::default(),
            ));
        }
        self.point();
    }

    /// Clicks on the page, or opens the link there in a new tab or window.
    fn click_page(&self, state: ElementState, button: MouseButton, event: InputEvent) {
        let Some(page) = self.tabs.page() else { return };
        if button == MouseButton::Left
            && self.modifiers == ModifiersState::SHIFT
            && let Some(link) = self.tabs.link.borrow().clone()
            && matches!(link.scheme(), "http" | "https")
        {
            if state == ElementState::Released {
                self.open_window(Some(link), private::is_private());
            }
            return;
        }
        let is_new_tab = match button {
            MouseButton::Left => keys::has_command(self.modifiers),
            MouseButton::Middle => true,
            _ => false,
        };
        if !is_new_tab {
            self.note_page_input(page.id());
            let id = page.notify_input_event(event);
            let link = self.tabs.link.borrow().clone();
            (self.tabs).note_page_input(id, state == ElementState::Pressed, link);
            return;
        }
        if state == ElementState::Pressed {
            return;
        }
        let point = self.tabs.on_page(self.cursor);
        let scale = page.device_pixels_per_css_pixel().get();
        let script = format!(
            "(e => e && (/^I?FRAME$/.test(e.nodeName) || e.closest('a[href]')?.href))\
             (document.elementFromPoint({}, {}))",
            point.x / scale,
            point.y / scale
        );
        let tabs = self.tabs.clone();
        // The page cannot look into a frame, but the engine says which link is under the mouse.
        let in_frame = self.tabs.link.borrow().clone();
        let button = keys::mouse_button(button);
        let on_screen = on_screen::point(&self.window, self.cursor);
        page.clone().evaluate_javascript(script, move |link| {
            let link = match link {
                Ok(JSValue::String(link)) => Url::parse(&link).ok(),
                Ok(JSValue::Boolean(true)) => in_frame,
                _ => None,
            };
            match link {
                Some(link) if matches!(link.scheme(), "http" | "https") => {
                    tabs.open(Some(link), false);
                }
                // Not a link, so the page gets the click after all.
                _ => {
                    for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
                        let event = MouseButtonEvent::new(action, button, point.into());
                        let id = page.notify_input_event(InputEvent::MouseButton(
                            event.on_screen(on_screen),
                        ));
                        tabs.note_page_input(id, matches!(action, MouseButtonAction::Down), None);
                    }
                }
            }
        });
    }

    fn click(&mut self, button: MouseButton) {
        let Some(target) = self.target() else {
            return self.press_on_frame(button);
        };
        self.click_target(target, button);
    }

    fn click_target(&mut self, target: Target, button: MouseButton) {
        if self.click_bar(target, button) {
            return;
        }
        match (target, button) {
            (Target::Tab(index) | Target::CloseTab(index), MouseButton::Middle)
            | (Target::CloseTab(index), MouseButton::Left) => self.close_tabs([index]),
            (Target::Extension(index), MouseButton::Right) => self.open_button_menu(index),
            (Target::Address, MouseButton::Right) => self.right_click_address(),
            (Target::NewTab | Target::Side | Target::SideToggle, MouseButton::Right) => {
                self.open_tab_menu(None)
            }
            (target, MouseButton::Right) => {
                if let Some(index) = Self::tab_target(target) {
                    self.open_tab_menu(Some(index));
                }
            }
            (_, button) if button != MouseButton::Left => {}
            (Target::Tab(index), _) => self.press_on_tab(index),
            (Target::NewTab, _) => {
                self.tabs.open(None, true);
            }
            (Target::SideToggle, _) => self.fold_side(),
            (Target::StopCapture, MouseButton::Left) => self.tabs.stop_captures(),
            (Target::Capture, MouseButton::Left) => self.show_capturing_tab(),
            (Target::StopCapture | Target::Capture, _) => {}
            (Target::SideEdge, _) => self.press_on_side_edge(),
            (Target::Back, _) => self.back(),
            (Target::Forward, _) => self.forward(),
            (Target::Reload, _) => self.reload_or_stop(),
            (Target::Address, _) => self.click_address(),
            (Target::Shield, _) => self.open_shield_menu(),
            (Target::Site, _) => self.open_site_menu(),
            (Target::Film, _) => self.tabs.toggle_small_window(),
            (Target::Map, _) => self.walk_in_map(),
            (Target::Profile, _) => self.open_profile_menu(),
            (Target::Reader, _) => self.toggle_reader(),
            (Target::Menu, _) => self.open_main_menu(),
            (Target::Update, _) => self.open_update_menu(),
            (Target::Focus, _) => self.open_focus_menu(),
            (Target::Downloads, _) => self.show_downloads(),
            (Target::Extension(index), _) => {
                if let Some(id) = self.extensions.ids().get(index).cloned() {
                    self.click_extension(&id);
                }
            }
            _ => {}
        }
    }

    fn scroll(&mut self, delta: MouseScrollDelta) {
        self.alt_since = None;
        let (x, y, mode) = match delta {
            MouseScrollDelta::LineDelta(x, y) => {
                let notch = NOTCH * self.window.scale_factor();
                let (x, y) = (f64::from(x) * notch, f64::from(y) * notch);
                (x, y, WheelMode::DeltaLine)
            }
            MouseScrollDelta::PixelDelta(delta) => (delta.x, delta.y, WheelMode::DeltaPixel),
        };
        let is_on_suggestions = self
            .suggestions
            .as_ref()
            .is_some_and(|suggestions| suggestions.contains(self.cursor));
        if is_on_suggestions || self.scroll_menu(y) {
            return;
        }
        if let Some(dialog) = &mut self.capture_dialog {
            dialog.scroll(y);
            return self.window.request_redraw();
        }
        if self.printing.is_some() {
            return self.scroll_printing(y);
        }
        let is_on_popup =
            (self.popup.as_ref()).is_some_and(|popup| popup.point(self.cursor).is_some());
        if !is_on_popup && self.on_devtools() {
            self.scroll_dock(x, y);
            return;
        }
        if !is_on_popup && self.scroll_side(y) {
            return;
        }
        let is_on_panel = !is_on_popup && self.is_on_panel();
        let event = |point: DevicePoint| {
            InputEvent::Wheel(WheelEvent::new(
                WheelDelta { x, y, z: 0.0, mode },
                point.into(),
                keys::modifiers(self.modifiers),
            ))
        };
        if is_on_panel {
            if self.side_panel.has_mouse() && !keys::has_command(self.modifiers) {
                self.send_to_panel(event);
            }
        } else if let Some(popup) = &self.popup
            && let Some(point) = popup.point(self.cursor)
        {
            popup.notify_input_event(event(point));
        } else if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
            overlay.scroll(y);
            self.window.request_redraw();
        } else if self.is_mouse_on_page {
            if keys::has_command(self.modifiers) {
                self.zoom(Some(y > 0.0));
            } else if let Some(page) = self.tabs.page() {
                page.notify_input_event(event(self.tabs.on_page(self.cursor)));
            }
        }
    }

    // The keyboard

    fn key(&mut self, event: &KeyEvent) {
        self.mend_focus();
        self.use_key(event);
        self.mend_focus();
    }

    fn use_key(&mut self, event: &KeyEvent) {
        let is_down = event.state == ElementState::Pressed;
        if self.capture_dialog_key(event) || self.watch_alt(event) {
            return;
        }
        if is_down {
            self.note_input();
            if self.panel_key(event) {
                return;
            }
            if let Some(dialog) = &self.import
                && !self.is_address_focused
            {
                let wish = match event.logical_key {
                    Key::Named(NamedKey::Escape) => Some(import_dialog::Wish::Close),
                    Key::Named(NamedKey::Enter) if !event.repeat => Some(dialog.accept()),
                    _ => None,
                };
                if let Some(wish) = wish {
                    return self.use_import(wish);
                }
            }
            if !self.is_address_focused && self.printing_key(event) {
                return;
            }
            if event.logical_key == Key::Named(NamedKey::F12) && self.import.is_none() {
                if !event.repeat {
                    self.toggle_devtools();
                }
                return;
            }
            if self.is_finding()
                && self.popup.is_none()
                && self.menus.is_empty()
                && event.logical_key == Key::Named(NamedKey::Escape)
            {
                return self.close_find_bar();
            }
            if self.devtools_focused() && !self.is_for_browser(event) {
                return self.devtools_key(event);
            }
            // First those of extensions, as in Chromium.
            if self.extension_command(event.physical_key)
                || self.interface_shortcut(event)
                || self.shortcut(event)
                || self.extension_button(event.physical_key)
            {
                return;
            }
        }
        if !self.menus.is_empty() || self.editor.is_some() {
            if is_down && self.menus.is_empty() {
                self.editor_key(event);
            } else if is_down {
                self.menu_key(event);
            }
            return;
        }
        if self.popup.is_none() && self.strip_key(event) {
            return;
        }
        if self.devtools_focused() {
            if is_down {
                self.devtools_key(event);
            }
            return;
        }
        let keyboard_event = keys::keyboard_event(event, self.modifiers);
        if let Some(popup) = &self.popup {
            if is_down {
                self.note_page_input(popup.id());
            }
            popup.notify_input_event(InputEvent::Keyboard(keyboard_event));
        } else if self.is_address_focused {
            if is_down {
                self.type_address(event);
            }
        } else if self.printing.is_some() {
            // Nothing on the page works while it is being printed.
        } else if overlay(&mut self.overlays, &self.tabs).is_some() {
            if is_down {
                self.overlay_key(event);
            }
        } else if self.is_finding() {
            if is_down {
                self.find_key(event);
            }
        } else if self.shown_password_window().is_some() {
            if is_down {
                self.password_key(event);
            }
        } else if self.shown_passkey_window().is_some() {
            if is_down {
                self.passkey_key(event);
            }
        } else if self.is_answering() {
            if is_down {
                self.answer_key(event);
            }
        } else if self.focus.is_some() {
            // It has used the key already if it could.
        } else if self.side_panel.is_focused() {
            if is_down && let Some(panel) = self.side_panel.page_id() {
                self.note_page_input(panel);
            }
            self.side_panel
                .notify_input_event(InputEvent::Keyboard(keyboard_event));
        } else if let Some(page) = self.tabs.page() {
            let is_text = matches!(event.logical_key, Key::Character(_));
            if is_down && is_text && !keys::has_command(self.modifiers) {
                self.tabs.note_typing();
            }
            let is_save = is_down
                && !event.repeat
                && self.modifiers == keys::COMMAND
                && matches!(&event.logical_key, Key::Character(key) if key.eq_ignore_ascii_case("s"));
            let is_tab = is_down
                && matches!(event.logical_key, Key::Named(NamedKey::Tab))
                && self.modifiers.difference(ModifiersState::SHIFT).is_empty();
            let event = InputEvent::Keyboard(keyboard_event);
            let is_down = is_press(&event);
            if is_down == Some(true) {
                self.note_page_input(page.id());
            }
            let id = page.notify_input_event(event);
            if is_tab {
                self.tabs.tab_key.set(Some((id, !self.modifiers.shift_key())));
            }
            if is_save {
                self.tabs.save_key.set(Some(id));
            }
            if let Some(is_down) = is_down {
                self.tabs.note_page_input(id, is_down, None);
            }
        }
    }

    /// Returns whether the key was one of the browser's own.
    fn shortcut(&mut self, event: &KeyEvent) -> bool {
        const CONTROL: ModifiersState = ModifiersState::CONTROL;
        const ALT: ModifiersState = ModifiersState::ALT;
        const IS_MAC: bool = cfg!(target_os = "macos");
        let control_shift = CONTROL | ModifiersState::SHIFT;
        let command_shift = keys::COMMAND | ModifiersState::SHIFT;
        let command_alt = keys::COMMAND | ALT;
        let modifiers = self.modifiers;
        let last = self.tabs.count().saturating_sub(1);
        match &event.logical_key {
            Key::Named(key) => match (key, modifiers) {
                // The address bar has its own steps for it.
                (NamedKey::Escape, _) if self.suggestions.is_some() => return false,
                (NamedKey::Escape, _) => {
                    // Forgets what was typed.
                    let editor = self.editor.take();
                    self.window.request_redraw();
                    let has_closed = self.close_popup() || editor.is_some();
                    if !has_closed && !event.repeat && self.is_page_focused() {
                        // The page gets the key too.
                        self.stop();
                    }
                    return has_closed;
                }
                // On a Mac these move the cursor in a text box by a word.
                (NamedKey::ArrowLeft, ALT) if !IS_MAC => self.back(),
                (NamedKey::ArrowRight, ALT) if !IS_MAC => self.forward(),
                (NamedKey::ArrowLeft, _) if IS_MAC && modifiers == command_alt => {
                    self.tabs.step(false);
                }
                (NamedKey::ArrowRight, _) if IS_MAC && modifiers == command_alt => {
                    self.tabs.step(true);
                }
                (NamedKey::Home, ALT) => self.go_home(),
                (NamedKey::F3, _) => self.find_next(!modifiers.shift_key()),
                (NamedKey::F5, _) => self.reload(),
                (NamedKey::F9, _) if modifiers.is_empty() => {
                    if !event.repeat {
                        self.toggle_reader();
                    }
                }
                (NamedKey::F11, _) => self.tabs.set_fullscreen(!self.tabs.is_fullscreen.get()),
                (NamedKey::F4, CONTROL) => self.close_tabs([self.tabs.active_index()]),
                (NamedKey::Tab, CONTROL) => self.next_tab(true),
                (NamedKey::PageDown, CONTROL) => self.tabs.step(true),
                (NamedKey::PageDown, _) if modifiers == control_shift => self.shift_tab(true),
                (NamedKey::PageUp, _) if modifiers == control_shift => self.shift_tab(false),
                (NamedKey::PageUp, CONTROL) => self.tabs.step(false),
                (NamedKey::Tab, _) if modifiers == control_shift => self.next_tab(false),
                (NamedKey::Delete, _) if modifiers == command_shift => self.open_history_menu(),
                // The key that a Mac calls Delete.
                (NamedKey::Backspace, _) if IS_MAC && modifiers == command_shift => {
                    self.open_history_menu();
                }
                _ => return false,
            },
            Key::Character(key) => match (key.to_lowercase().as_str(), modifiers) {
                ("[", keys::COMMAND) if IS_MAC => self.back(),
                ("]", keys::COMMAND) if IS_MAC => self.forward(),
                ("[" | "{", _) if IS_MAC && modifiers == command_shift => self.tabs.step(false),
                ("]" | "}", _) if IS_MAC && modifiers == command_shift => self.tabs.step(true),
                ("j", keys::COMMAND) => {
                    if self.download_list.is_none() {
                        self.show_downloads();
                    } else {
                        self.close_popup();
                    }
                }
                (",", keys::COMMAND) => self.open_settings(""),
                ("d", keys::COMMAND) => self.bookmark_page(),
                ("b", _) if modifiers == command_shift => self.toggle_bar(),
                ("," | "<", _) if modifiers == command_shift => self.toggle_vertical_tabs(),
                ("t", keys::COMMAND) => {
                    self.tabs.open(None, true);
                }
                ("n", keys::COMMAND) => self.open_window(None, false),
                ("n", _) if modifiers == command_shift => self.open_window(None, true),
                ("w", keys::COMMAND) => self.close_tabs([self.tabs.active_index()]),
                ("l" | "k" | "e", keys::COMMAND) | ("d", ALT) => self.focus_address(true),
                ("r", keys::COMMAND) => self.reload(),
                ("r", _) if modifiers == command_shift => self.reload(),
                ("t", _) if modifiers == command_shift => self.reopen_tab(),
                ("w", _) if modifiers == command_shift => self.leave(Leaving::Window),
                ("o", keys::COMMAND) => self.open_file(),
                ("p", keys::COMMAND) => self.print_page(),
                // Pages with documents save them with this.
                ("s", keys::COMMAND) if self.popup.is_some() || self.is_page_focused() => {
                    return false;
                }
                ("s", keys::COMMAND) => self.save_page(),
                ("f", keys::COMMAND) => self.open_find_bar(),
                ("g", keys::COMMAND) => self.find_next(true),
                ("g", _) if modifiers == command_shift => self.find_next(false),
                ("+" | "=", _) if modifiers.difference(command_shift).is_empty() => {
                    if !keys::has_command(modifiers) {
                        return false;
                    }
                    self.zoom(Some(true));
                }
                ("-", keys::COMMAND) => self.zoom(Some(false)),
                ("0", keys::COMMAND) => self.zoom(None),
                ("9", keys::COMMAND) => self.tabs.activate(last),
                (key, keys::COMMAND) => match key.parse::<usize>() {
                    Ok(number @ 1..=8) => self.tabs.activate(number - 1),
                    _ => return false,
                },
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    /// The keys that an extension suggests for something.
    fn extension_command(&mut self, physical_key: PhysicalKey) -> bool {
        let command = self
            .shortcuts
            .iter()
            .find(|shortcut| is_pressed(&shortcut.keys, physical_key, self.modifiers));
        if let Some(shortcut) = command {
            let id = shortcut.extension_id.clone();
            if let Some(popup) = self.extensions.run_command(&id, &shortcut.command) {
                self.show_popup(&id, popup);
            }
            return true;
        }
        false
    }

    /// Alt+1 is the first extension's button. On a Mac it types a character, so it is Ctrl+1.
    fn extension_button(&mut self, physical_key: PhysicalKey) -> bool {
        let modifier = if cfg!(target_os = "macos") {
            ModifiersState::CONTROL
        } else {
            ModifiersState::ALT
        };
        if self.modifiers == modifier
            && let Some(number) = digit(physical_key)
            && let Some(id) = self.extensions.ids().get(number - 1).cloned()
        {
            self.click_extension(&id);
            return true;
        }
        false
    }

    fn ime(&mut self, event: Ime) {
        if self.editor.is_none() && matches!(self.focus, Some(Spot::Tab(_) | Spot::Bar(_))) {
            return;
        }
        if let Some(editor) = &mut self.editor {
            if let Ime::Commit(text) = event {
                editor.field().insert(&text);
                self.window.request_redraw();
            }
            return;
        }
        if let Some(popup) = &self.popup {
            self.tabs.note_typing();
            for event in keys::ime_events(event, &mut self.is_composing) {
                popup.notify_input_event(InputEvent::Ime(event));
            }
        } else if self.devtools_focused() {
            if let Ime::Commit(text) = event {
                self.insert_in_dock(&text);
            }
        } else if self.is_finding() {
            if let Ime::Commit(text) = event {
                self.find_text(&text);
            }
        } else if let Some(window) = self.shown_password_window()
            && !self.is_address_focused
        {
            if let Ime::Commit(text) = event {
                self.password_windows[window].field().insert(&text);
                self.window.request_redraw();
            }
        } else if self.shown_passkey_window().is_some() && !self.is_address_focused {
            if let Ime::Commit(text) = event
                && let Some(field) = self.passkey_window().and_then(|window| window.field())
            {
                field.insert(&text);
                self.window.request_redraw();
            }
        } else if self.is_address_focused {
            match event {
                Ime::Preedit(text, _) => self.address.compose(&text),
                Ime::Commit(text) => {
                    self.address.insert(&text);
                    self.is_address_edited = true;
                    self.suggest(true);
                }
                Ime::Enabled => {}
                Ime::Disabled => self.address.compose(""),
            }
            self.redraw_strip();
        } else if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
            if let (Ime::Commit(text), Some(field)) = (event, overlay.field()) {
                field.insert(&text);
                self.window.request_redraw();
            }
        } else if self.is_answering() {
            if let Ime::Commit(text) = event {
                self.answer_text(&text);
            }
        } else if self.side_panel.is_focused() {
            for event in keys::ime_events(event, &mut self.is_composing) {
                self.side_panel.notify_input_event(InputEvent::Ime(event));
            }
        } else if let Some(page) = self.tabs.page() {
            for event in keys::ime_events(event, &mut self.is_composing) {
                page.notify_input_event(InputEvent::Ime(event));
            }
        }
    }

    /// Goes to the first of the pages to start with, or to an empty tab.
    fn go_home(&mut self) {
        match self.settings.start_pages.first().cloned() {
            Some(page) => self.go(page, false, true),
            None => _ = self.tabs.open(None, true),
        }
    }

    /// Moves the active tab by one place.
    fn shift_tab(&self, forward: bool) {
        let index = self.tabs.active_index();
        let to = if forward {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        self.tabs.move_tab(index, to);
    }

    fn open_file(&self) {
        let chosen = self.chosen_files.clone();
        let waker = self.waker.clone();
        files::open(&self.window, move |path| {
            chosen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(path);
            waker.wake();
        });
    }

    fn open_chosen_files(&mut self) {
        let chosen = std::mem::take(
            &mut *self
                .chosen_files
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for path in chosen {
            if files::can_be_added(&path) {
                self.open_extension(&path);
                continue;
            }
            if let Ok(url) = Url::from_file_path(path) {
                let is_empty = self.tabs.url().is_none();
                self.go(url, !is_empty, true);
            }
        }
    }

    fn reload(&mut self) {
        self.drop_password_window();
        self.tabs.reload();
    }

    /// What the button does that is a cross while the page loads.
    fn reload_or_stop(&mut self) {
        let (stops, since) = self.stops_since;
        if since.elapsed() < TOO_SOON {
            // It has just become the other one, so that is not what the user wanted.
            return;
        }
        match stops {
            true => self.stop(),
            false => self.reload(),
        }
    }

    fn stop(&mut self) {
        if self.tabs.can_stop() {
            self.drop_password_window();
            self.tabs.stop();
            self.window.request_redraw();
        }
    }

    /// Whether keys go to the page, and not to something of the browser's own.
    fn is_page_focused(&mut self) -> bool {
        self.menus.is_empty()
            && !self.is_address_focused
            && !self.is_finding()
            && !self.side_panel.is_focused()
            && self.focus.is_none()
            && !self.tabs.is_fullscreen.get()
            && self.printing.is_none()
            && overlay(&mut self.overlays, &self.tabs).is_none()
    }

    fn back(&mut self) {
        self.step(false);
    }

    fn forward(&mut self) {
        self.step(true);
    }

    fn step(&mut self, is_forward: bool) {
        if let Some(tab) = self.tabs.id_at(self.tabs.active_index()) {
            self.leave(Leaving::Step(tab, is_forward));
        }
    }

    fn step_now(&mut self, is_forward: bool) {
        self.drop_password_window();
        self.tabs.go(is_forward);
    }

    /// Goes to an address in the active tab.
    fn load(&mut self, url: Url) {
        match self.tabs.id_at(self.tabs.active_index()) {
            // That does not leave the page.
            Some(tab) if !servo::leads_outside(&url) => self.leave(Leaving::Load(tab, url)),
            _ => self.load_now(url),
        }
    }

    fn load_now(&mut self, url: Url) {
        self.drop_password_window();
        self.tabs.load(url);
    }

    /// Makes the page larger or smaller by one step, or puts it back to normal.
    fn zoom(&self, larger: Option<bool>) {
        let Some(page) = self.tabs.page() else { return };
        page.set_page_zoom(match larger {
            Some(_) => next_zoom(page.page_zoom(), larger),
            None => self.tabs.zoom.get(),
        });
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop_reading();
        self.end_book();
        #[cfg(windows)]
        self.film.take();
        self.shared.windows.remove(self.id);
        self.password_windows.clear();
        self.passkeys = Passkeys::default();
        // These hold on to the pages and the engine, which close when nothing does.
        self.printing.take();
        self.popup.take();
        self.side_panel.close_all();
        self.extensions.window_closed(self.id);
        self.overlays.clear();
        self.tabs.close_all();
        self.tabs.stop_drawing();
    }
}

impl Browser {
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    fn come_to_front(&self, event_loop: &ActiveEventLoop) {
        self.window.set_minimized(false);
        self.window.focus_window();
        // Wayland lets no window come to the front by itself, but desktops show this.
        #[cfg(target_os = "linux")]
        if winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(event_loop) {
            let attention = Some(winit::window::UserAttentionType::Informational);
            self.window.request_user_attention(attention);
        }
    }
}

impl Browser {
    /// Does what is due. Returns when to come again.
    fn tick(&mut self) -> Option<Instant> {
        let dropping = self.tick_dropping();
        let printing = self.update_printing();
        let side = self.tick_side();
        let pop_ups = self.tick_pop_ups();
        let usage_note = self.tick_usage_note();
        let shore = self.tick_start_page();
        let menus = self.tick_menus();
        let companion = self.tick_companion();
        let focus = self.tick_focus();
        let film = self.tick_film();
        let press = self.look_for_long_press();
        self.draw_if_overdue();
        let tabs = self.tabs.clone();
        let session = (self.session.as_mut()).and_then(|session| session.tick(|| tabs.saved()));
        self.leave_page();
        let accessible = self.tick_accessible();
        let next = self.tabs.tick().into_iter();
        next.chain(session)
            .chain(accessible)
            .chain(dropping)
            .chain(side)
            .chain(printing)
            .chain(pop_ups)
            .chain(usage_note)
            .chain(shore)
            .chain(menus)
            .chain(companion)
            .chain(focus)
            .chain(film)
            .chain(press)
            .min()
    }
}

/// Work for Servo waits until the window has no other events, but not for longer than this. While
/// someone moves or resizes the window, Windows never says that there are none.
const LONGEST_WAIT: Duration = Duration::from_millis(50);

/// How long the system can take to ask for a redraw. It normally does within one picture.
const LONGEST_UNDRAWN: Duration = Duration::from_millis(250);

/// What other programs, the system and private windows ask for.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, PartialEq)]
pub enum Request {
    /// None is an empty tab.
    Open(Option<Url>),
    /// For the window that was used last, without a new tab.
    Front,
    /// The same in a new window. Whether `private::answer` is expected.
    Window {
        url: Option<Url>,
        is_asked: bool,
    },
    /// From the process with the private windows, by its number.
    PrivateOpened(u64),
    #[cfg(target_os = "macos")]
    PrivateFront(u64),
    /// The same, and the number of its request.
    #[cfg(target_os = "macos")]
    PrivateScript(u64, u64),
    PrivateEnded(u64),
    Quit,
}

struct App {
    waker: Waker,
    requests: Receiver<Request>,
    last_turn: Instant,
    /// Servo has work for the main thread.
    is_awake: bool,
    options: Options,
    private_windows: PrivateWindows,
    #[cfg(target_os = "macos")]
    private_front_number: Option<u64>,
    /// None before the first window.
    shared: Option<Rc<Shared>>,
    windows: Vec<Browser>,
    /// The one with a film, if there is one, and where the last one was.
    small_window: Option<SmallWindow>,
    small_window_place: Option<small_window::Place>,
    /// The window that is to be in front although the mouse was pressed in another. macOS brings
    /// that one to the front once more when the button is let go.
    front: Option<u64>,
    /// The button has been let go since then.
    is_front_due: bool,
    failure: Option<Box<dyn Error>>,
    /// How long a browser that measures drew after the page had loaded.
    drew_for: Duration,
    /// Whether only what came in that time still has to be heard.
    has_settled: bool,
    /// None for those that do not share, and once this one has finished.
    only: Option<running::Only>,
}

impl App {
    /// Closes everything, then starts the next one if this is a restart. Does nothing the second
    /// time.
    fn finish(&mut self) -> Result<(), Box<dyn Error>> {
        // Whoever starts now waits for the end of this one, and does not hand anything to it.
        self.requests = mpsc::channel().1;
        let restart = (self.shared.as_ref()).and_then(|shared| shared.restart.take());
        crate::start_page::film::close();
        // Saves the cookies, which the next one reads.
        self.close();
        // Page processes have given theirs by now, or are gone.
        servo::save_machine_code();
        // Page processes say theirs themselves.
        if !has_sandbox() && std::env::var_os("SANDERLING_MACHINE_CODE_COUNTS").is_some() {
            let counts = js::report_machine_code();
            let id = std::process::id();
            eprintln!("machine code counts: {{\"pid\":{id},\"counts\":{counts}}}");
        }
        // The next one would hand its tabs to this one otherwise.
        self.only = None;
        updates::finish();
        match restart {
            Some(restart) => Ok(restart.start()?),
            None => Ok(()),
        }
    }

    /// Lets Servo do its work, then finishes the measurement if it is time to.
    fn turn(&mut self, event_loop: &ActiveEventLoop) {
        self.is_awake = false;
        self.take_turn(event_loop);
        if event_loop.exiting() {
            // On Windows, winit waits for one more message before it ends, and there may be none.
            event_loop.set_control_flow(ControlFlow::Poll);
        }
        self.last_turn = Instant::now();
    }

    /// Opens, draws and closes the small window for films, as pages say.
    fn update_small_window(&mut self, event_loop: &ActiveEventLoop) {
        for index in 0..self.windows.len() {
            let messages = std::mem::take(&mut *self.windows[index].tabs.small_windows.borrow_mut());
            for (page, id, message) in messages {
                if let SmallWindowMessage::Open { size, is_paused, events } = message {
                    let opening = small_window::Opening { page, id, film: size, is_paused, events };
                    self.open_small_window(event_loop, index, opening);
                } else if let Some(small) = &mut self.small_window
                    && small.is_of(page, id)
                    && small.take(message)
                {
                    self.close_small_window(None);
                }
            }
        }
        // The page is gone or has crashed.
        if let Some(small) = &self.small_window
            && !self.windows.iter().any(|window| window.tabs.has_film_outside(small.page()))
        {
            self.close_small_window(None);
        }
    }

    fn open_small_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        index: usize,
        opening: small_window::Opening,
    ) {
        // The one before it, whose film stops.
        self.close_small_window(Some(false));
        let browser = &self.windows[index];
        let (page, events) = (opening.page, opening.events.clone());
        let is_allowed = !self.options.is_hidden() && browser.tabs.may_open_small_window(page);
        let title = browser.tabs.title_of(page);
        let window = is_allowed.then(|| {
            let last = self.small_window_place;
            SmallWindow::open(event_loop, opening, &title, &browser.window, last)
        });
        match window {
            Some(Ok(window)) => {
                browser.tabs.set_film_outside(page, true);
                self.small_window = Some(window);
                return;
            }
            Some(Err(error)) => eprintln!("sanderling: could not open a small window: {error}"),
            None => {}
        }
        // The film goes on in the page.
        let _ = events.send(SmallWindowEvent::Closed(true));
    }

    /// With None, the page knows already. Otherwise this says whether the film goes on there.
    fn close_small_window(&mut self, goes_on: Option<bool>) {
        let Some(small) = self.small_window.take() else {
            return;
        };
        self.small_window_place = Some(small.place());
        if let Some(goes_on) = goes_on {
            small.tell_closed(goes_on);
        }
        for window in &self.windows {
            window.tabs.set_film_outside(small.page(), false);
        }
    }

    fn small_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(small) = &mut self.small_window else {
            return;
        };
        let page = small.page();
        match small.event(event) {
            small_window::Outcome::Nothing => {}
            small_window::Outcome::Close => self.close_small_window(Some(false)),
            small_window::Outcome::BackToTab => {
                self.close_small_window(Some(true));
                let found = (self.windows.iter())
                    .find_map(|window| Some((window, window.tabs.index(page)?)));
                if let Some((window, index)) = found {
                    window.tabs.activate(index);
                    window.window.set_minimized(false);
                    window.window.focus_window();
                }
            }
        }
        // For when the buttons hide. There may be nothing else to wake up for.
        let Some(time) = self.small_window.as_mut().and_then(SmallWindow::tick) else {
            return;
        };
        let is_soonest = match event_loop.control_flow() {
            ControlFlow::Poll => false,
            ControlFlow::Wait => true,
            ControlFlow::WaitUntil(other) => time < other,
        };
        if is_soonest {
            event_loop.set_control_flow(ControlFlow::WaitUntil(time));
        }
    }

    fn take_turn(&mut self, event_loop: &ActiveEventLoop) {
        if !self.take_requests(event_loop) {
            return;
        }
        let Some(shared) = self.shared.clone() else {
            return;
        };
        shared.servo.spin_event_loop();
        let extensions_need = shared.extensions.tick();
        let script_needs = match &mut *shared.proxy_script.borrow_mut() {
            Some(runner) => runner.tick(&shared.proxies),
            None => None,
        };
        let extensions_need = extensions_need.into_iter().chain(script_needs).min();
        let notices_need = self.update_notifications(event_loop, &shared);
        let changes = shared.take_changes();
        for window in &mut self.windows {
            window.update(&changes);
            if window.tabs.look_for_captures() {
                window.update_notices();
            }
        }
        self.update_locations();
        self.answer_settings_pages(event_loop, &shared, changes.has_update_news);
        self.share_changes(&shared);
        self.fulfil_wishes(event_loop, &shared);
        let travel_needs = self.travel(event_loop, &shared);
        self.update_small_window(event_loop);
        if !self.close_finished(&shared) || shared.restart.borrow().is_some() {
            event_loop.exit();
            return;
        }
        if self.options.is_hidden()
            && let Some(reason) = self.windows.first().and_then(|window| window.tabs.no_sandbox())
        {
            self.options.measure = false;
            self.failure = Some(no_sandbox::lines(&reason).join(" ").into());
            event_loop.exit();
            return;
        }
        for window in self.windows.iter().filter(|window| window.has_drawn) {
            window.tabs.get_ready_to_draw();
        }
        if !self.options.measure {
            if self.options.pdf.is_some() {
                self.save_pdf(event_loop);
            }
            let mut next = extensions_need.into_iter().chain(travel_needs).chain(notices_need).min();
            for window in &mut self.windows {
                next = next.into_iter().chain(window.tick()).min();
            }
            let small_needs = self.small_window.as_mut().and_then(SmallWindow::tick);
            next = next.into_iter().chain(small_needs).min();
            event_loop.set_control_flow(match next {
                Some(time) => ControlFlow::WaitUntil(time),
                None => ControlFlow::Wait,
            });
            return;
        }
        let Some(browser) = self.windows.first_mut() else {
            return;
        };
        event_loop.set_control_flow(match extensions_need {
            Some(time) => ControlFlow::WaitUntil(time),
            None => ControlFlow::Wait,
        });
        // Windows never asks a hidden window to redraw, so draw here to measure the same work.
        let started = Instant::now();
        if browser.tabs.is_frame_ready.get() {
            browser.draw();
        }
        let Some(loaded_at) = browser.tabs.loaded_at.get() else {
            return;
        };
        // What the page did in this time, such as a new title, still has to be heard. Without a
        // graphics card the first pictures can take longer than the whole wait.
        self.drew_for += started.elapsed();
        let measure_at = loaded_at + SETTLE + self.drew_for.min(LONGEST_DRAWING);
        if Instant::now() < measure_at {
            let time = extensions_need.map_or(measure_at, |time| time.min(measure_at));
            event_loop.set_control_flow(ControlFlow::WaitUntil(time));
            return;
        }
        // This turn can have taken long itself. What the page told meanwhile comes with the next one.
        if !self.has_settled {
            self.has_settled = true;
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + LAST_WORDS));
            return;
        }
        // The loop can turn once more before it exits, and must not measure twice.
        self.options.measure = false;
        event_loop.exit();
        let result = browser
            .measurement(&self.options, loaded_at)
            .and_then(|measurement| Ok(serde_json::to_string(&measurement)?));
        match result {
            Ok(json) => println!("{json}"),
            Err(error) => self.failure = Some(error),
        }
    }

    /// Goes on with `--pdf`, and ends the browser once the file is there.
    fn save_pdf(&mut self, event_loop: &ActiveEventLoop) {
        let Some(browser) = self.windows.first_mut() else {
            return;
        };
        // Windows never asks a hidden window to redraw.
        if browser.tabs.is_frame_ready.get() {
            browser.draw();
        }
        // The page itself may ask, and that would open the window for printing.
        browser.tabs.print_request.take();
        let Some(path) = &self.options.pdf else {
            return;
        };
        if browser.tabs.loaded_at.get().is_none() {
            return;
        }
        if let Some(result) = browser.save_pdf(path) {
            self.options.pdf = None;
            self.failure = result.err().map(Into::into);
            event_loop.exit();
        }
    }

    /// Returns false if the browser is to end.
    fn take_requests(&mut self, event_loop: &ActiveEventLoop) -> bool {
        #[cfg(target_os = "macos")]
        for link in mac::take_links() {
            // The system gives it to any process of the app.
            if private::is_private() {
                private::open_normal(Some(&link));
            } else {
                self.open_link(event_loop, Some(link));
            }
        }
        let requests: Vec<_> = self.requests.try_iter().collect();
        for request in requests {
            match request {
                Request::Open(url) => self.open_link(event_loop, url),
                Request::Front => {
                    if let Some(window) = self.current() {
                        window.come_to_front(event_loop);
                    }
                }
                Request::Window { url, is_asked } => {
                    if let Some(start) = self.current().map(|window| window.start(url, None)) {
                        self.open_window(event_loop, start);
                        if let Some(window) = self.windows.last() {
                            window.allow_one_download(window.tabs.page().as_ref());
                            window.come_to_front(event_loop);
                        }
                    }
                    if is_asked {
                        private::answer();
                    }
                }
                Request::PrivateOpened(number) => self.private_windows.opened(number),
                #[cfg(target_os = "macos")]
                Request::PrivateFront(number) => {
                    if self.private_windows.is_current(number) {
                        self.private_front_number = Some(number);
                        mac::set_private_window_in_front();
                    }
                }
                #[cfg(target_os = "macos")]
                Request::PrivateScript(number, id) => {
                    if self.private_windows.is_current(number) {
                        let snapshot = (!mac::scripting_blocked()).then(mac::script_snapshot);
                        self.private_windows
                            .answer_script(number, id, snapshot.as_deref());
                    }
                }
                Request::PrivateEnded(number) => {
                    let ended_current = self.private_windows.ended(number);
                    #[cfg(target_os = "macos")]
                    {
                        if ended_current || self.private_front_number == Some(number) {
                            self.private_front_number = None;
                            mac::clear_private_window_in_front();
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    let _ = ended_current;
                }
                Request::Quit => {
                    event_loop.exit();
                    return false;
                }
            }
        }
        true
    }

    /// Opens it in a new tab. None is an empty one.
    fn open_link(&mut self, event_loop: &ActiveEventLoop, url: Option<Url>) {
        if let Some(window) = self.current() {
            window.tabs.note_use();
            let page = window.tabs.open(url, true);
            window.allow_one_download(page.as_ref());
            window.come_to_front(event_loop);
        }
    }

    /// The window that was used last.
    fn current(&mut self) -> Option<&mut Browser> {
        let current = self.shared.as_ref()?.windows.current();
        self.windows.iter_mut().find(|window| window.id == current)
    }

    /// Hands what one window has changed to the others.
    fn share_changes(&mut self, shared: &Shared) {
        let from = shared.settings_from.take();
        let source = self.windows.iter().find(|window| Some(window.id) == from);
        if let Some(settings) = source.map(|window| window.settings.clone()) {
            for window in &mut self.windows {
                if Some(window.id) != from {
                    window.settings_changed(settings.clone());
                }
            }
        }
        if let Some(from) = shared.bookmarks_from.take() {
            for window in self.windows.iter_mut().filter(|window| window.id != from) {
                window.refresh_bookmarks();
            }
            // They have only read what is there.
            shared.bookmarks_from.set(None);
        }
    }

    fn fulfil_wishes(&mut self, event_loop: &ActiveEventLoop, shared: &Shared) {
        let mut count = 0;
        for wish in shared.wishes.take() {
            match wish {
                WindowWish::Window(mut start) => {
                    if let Some(from) = &mut start.from {
                        from.step_on(count);
                    }
                    count += 1;
                    self.open_window(event_loop, start);
                }
                WindowWish::Private(url) => self.private_windows.open(url),
                WindowWish::Normal(url) => private::open_normal(url.as_ref()),
                WindowWish::MoveTab { tab, from, to } => {
                    self.move_tab(event_loop, shared, tab, from, to);
                }
                WindowWish::Restart => self.prepare_restart(shared),
            }
        }
    }

    /// What the user has done with the notifications of sites. Returns when to come again.
    fn update_notifications(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
    ) -> Option<Instant> {
        let notifications = &shared.notifications;
        let next = notifications.tick(|page| shared.windows.with_tab(page).is_some());
        if !crate::permissions::taken_back(Kind::Notifications).is_empty() {
            notifications.permissions_changed();
            shared.push.permissions_changed(shared);
        }
        for page in notifications.take_clicked() {
            if let Some((_, tabs)) = shared.windows.with_tab(page) {
                tabs.note_action_on(page);
            }
        }
        for page in notifications.take_wanted() {
            let Some((id, _)) = shared.windows.with_tab(page) else {
                continue;
            };
            let _ = sanderling::extensions::Tabs::activate(&*shared.windows, page);
            if let Some(window) = self.windows.iter().find(|window| window.id == id) {
                window.come_to_front(event_loop);
            }
        }
        for Opening { url, origin, answer } in notifications.take_openings() {
            let page = self.current().map(|window| {
                window.tabs.note_use();
                let page = window.tabs.open_for_worker(url, origin);
                window.come_to_front(event_loop);
                page.id()
            });
            if let Some(answer) = answer {
                let _ = answer.send(page);
            }
        }
        next.into_iter().chain(shared.push.tick(shared)).min()
    }

    fn open_window(&mut self, event_loop: &ActiveEventLoop, start: Start) {
        let shared = self.shared.clone();
        match Browser::open(event_loop, &self.waker, &self.options, shared, start) {
            Ok(window) => {
                self.front = Some(window.id);
                self.windows.push(window);
            }
            Err(error) => eprintln!("sanderling: could not open a window: {error}"),
        }
    }

    /// Closes the windows that are done. Returns false once there are no others.
    fn close_finished(&mut self, shared: &Shared) -> bool {
        let is_done = |window: &Browser| window.tabs.count() == 0 || window.is_closing;
        while let Some(index) = self.windows.iter().position(is_done) {
            if self.windows.len() == 1 {
                return false;
            }
            let mut window = self.windows.remove(index);
            window.window.set_visible(false);
            window.close_popup();
            let saved = window.tabs.saved_before_closing();
            if let Some(session) = &mut window.session {
                session.close(saved.clone(), None);
            }
            shared.keep_closed(saved);
            window.tabs.tell_closing();
            drop(window);
            for window in &self.windows {
                window.tabs.release_soon();
            }
        }
        true
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.close();
    }
}

impl App {
    fn close(&mut self) {
        let Some(shared) = self.shared.take() else {
            return;
        };
        self.small_window = None;
        let current = shared.windows.current();
        if let Some(window) = self.windows.iter().find(|window| window.id == current) {
            window.save_window();
        }
        // Writing can take a moment, which nobody has to watch.
        for window in &mut self.windows {
            window.window.set_visible(false);
        }
        // The others come back with the window that was used last.
        self.windows.sort_by_key(|window| window.id == current);
        let mut others = Vec::new();
        while let Some(window) = self.windows.get_mut(others.len()) {
            let saved = window.tabs.saved();
            let is_last = window.id == current;
            let with = is_last.then(|| std::mem::take(&mut others));
            if let Some(session) = &mut window.session {
                session.close(saved.clone(), with);
            }
            if is_last {
                break;
            }
            others.push(saved);
        }
        shared.close();
        // The engine goes before what it draws on.
        let canvases: Vec<_> = (self.windows.iter())
            .map(|window| (window.context.clone(), window.window.clone()))
            .collect();
        self.windows.clear();
        drop(shared);
        drop(canvases);
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.shared.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            mac::add_window_menu();
            if self.options.url.is_none() && !private::is_private() {
                self.options.url = mac::take_first_link();
            }
        }
        let start = Start {
            url: self.options.url.clone(),
            ..Start::default()
        };
        match Browser::open(event_loop, &self.waker, &self.options, None, start) {
            Ok(window) => {
                let shared = window.shared.clone();
                self.shared = Some(shared.clone());
                self.windows.push(window);
                if private::is_private() {
                    private::answer();
                }
                #[cfg(target_os = "macos")]
                mac::set_script_source(Rc::downgrade(&shared.windows));
            }
            Err(error) => {
                self.failure = Some(error);
                event_loop.exit();
            }
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            self.turn(event_loop);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: Wake) {
        // Before the work, so that what comes in during it wakes the event loop again.
        self.waker.is_waking.store(false, Ordering::Release);
        self.is_awake = true;
        if self.last_turn.elapsed() > LONGEST_WAIT {
            self.turn(event_loop);
        }
    }

    /// Input and redraws are done. A busy page wakes the event loop all the time, and would never
    /// let them through if its work came first.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if cfg!(target_os = "macos") && std::mem::take(&mut self.is_front_due) {
            // Only now, because macOS does it after the event.
            let front = self.front.take();
            if let Some(window) = self.windows.iter().find(|window| Some(window.id) == front) {
                window.window.focus_window();
            }
        }
        if self.is_awake {
            self.turn(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if (self.small_window.as_ref()).is_some_and(|small| small.is(id)) {
            return self.small_window_event(event_loop, event);
        }
        let Some(index) = (self.windows.iter()).position(|browser| browser.window.id() == id)
        else {
            return;
        };
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::Ime(_)
                | WindowEvent::CursorMoved { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::Touch(_)
                | WindowEvent::Focused(true)
        ) {
            // The memory that is given back while nobody uses the browser is that of all windows.
            for browser in &self.windows {
                browser.tabs.note_use();
            }
        }
        if let WindowEvent::MouseInput { state, .. } = &event {
            match state {
                ElementState::Pressed => self.front = None,
                ElementState::Released => self.is_front_due = self.front.is_some(),
            }
        }
        if let WindowEvent::Touch(touch) = &event {
            match touch.phase {
                TouchPhase::Started => self.front = None,
                TouchPhase::Ended => self.is_front_due = self.front.is_some(),
                TouchPhase::Moved | TouchPhase::Cancelled => {}
            }
        }
        if self.travel_takes(&event) {
            return self.turn(event_loop);
        }
        let browser = &mut self.windows[index];
        browser.accessible.window_event(&browser.window, &event);
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::Touch(_)
                | WindowEvent::DroppedFile(_)
                | WindowEvent::Focused(true)
        ) {
            browser.shared.windows.set_current(browser.id);
        }
        match event {
            WindowEvent::CloseRequested => browser.leave(Leaving::Window),
            WindowEvent::RedrawRequested => browser.draw(),
            WindowEvent::Resized(_) => browser.resized(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                browser.window.set_screen_scale(scale_factor);
                browser.scale_changed();
            }
            WindowEvent::ThemeChanged(_) => browser.apply_appearance(),
            WindowEvent::Moved(_) => browser.frame_changed(),
            WindowEvent::Focused(true) => {
                if self.options.is_plain() {
                    profiles::note_use();
                }
                browser.refresh_profiles();
                browser.focus_frame(true);
                browser.watch_start_page(true);
                browser.refresh_bookmarks();
                browser.shared.text_size.refresh(&browser.window);
                browser.shared.system_theme.refresh();
                browser.shared.proxies.refresh();
                // Windows gives the frame the system's theme again whenever a setting changes.
                #[cfg(windows)]
                browser.apply_appearance();
                if let Some(history) = &browser.history {
                    history.borrow_mut().refresh();
                }
                #[cfg(target_os = "macos")]
                if private::is_private() {
                    private::tell_front();
                } else {
                    mac::clear_private_window_in_front();
                }
            }
            WindowEvent::Focused(false) => {
                browser.focus_frame(false);
                browser.watch_start_page(false);
                browser.tabs.stop_cycling();
                browser.close_suggestions();
                browser.alt_since = None;
                browser.forget_fingers();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                browser.modifiers = modifiers.state();
                let held = keys::modifiers(browser.modifiers);
                browser.servo.set_held_modifiers(held);
                if !browser.modifiers.control_key() {
                    browser.tabs.stop_cycling();
                }
            }
            WindowEvent::KeyboardInput {
                event,
                // Keys that were already down when the window got the focus.
                is_synthetic: false,
                ..
            } => {
                browser.note_usage();
                browser.key(&event);
            }
            WindowEvent::Ime(event) => browser.ime(event),
            // X11 moves the mouse along with a finger.
            WindowEvent::CursorMoved { .. } if browser.touching.is_for_page() => {}
            WindowEvent::CursorMoved { position, .. } => browser.mouse_moved(position),
            WindowEvent::CursorLeft { .. } => browser.mouse_left(),
            WindowEvent::MouseInput { state, button, .. } => {
                browser.mouse_is_back();
                let button = browser.meant_button(state, button);
                browser.mouse_button(state, button);
                // Afterwards, so that a note does not come up under the mouse.
                browser.note_usage();
            }
            WindowEvent::Touch(touch) => {
                browser.touch(&touch);
                browser.note_usage();
            }
            // Only from the touchpads of Macs.
            WindowEvent::PinchGesture { delta, .. } if delta.is_finite() => {
                if browser.is_mouse_on_page
                    && let Some(page) = browser.tabs.page()
                {
                    page.adjust_pinch_zoom(
                        1.0 + delta as f32,
                        browser.tabs.on_page(browser.cursor),
                    );
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                browser.mouse_is_back();
                browser.scroll(delta);
            }
            WindowEvent::HoveredFile(path) => browser.files_hover(path),
            WindowEvent::HoveredFileCancelled => browser.files_left(),
            WindowEvent::DroppedFile(path) => browser.file_dropped(path),
            _ => {}
        }
        self.turn(event_loop);
    }

    /// Quit in the menu of a Mac ends the process right after this, without returning to `run`.
    /// Closing the browser writes what has to be kept.
    #[cfg(target_os = "macos")]
    fn exiting(&mut self, _: &ActiveEventLoop) {
        // Nothing runs after this when it was asked to quit.
        if let Err(error) = self.finish() {
            eprintln!("sanderling: {error}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn view<'a>(
    window: &Window,
    theme: Theme,
    tabs: &Tabs,
    views: &'a [strip::TabView],
    address: &'a TextField,
    is_address_focused: bool,
    site: Option<SiteView>,
    shield: ShieldView,
    update: Option<UpdateView>,
    focus: Option<FocusView>,
    downloads: Option<DownloadsView>,
    extensions: &'a [ButtonView],
    profile: Option<&'a About>,
    bookmarks: Option<&'a BookmarksView>,
    capture: Option<&'a CaptureSign>,
    is_bookmarked: Option<bool>,
    drop: Option<DropPlace>,
    hovered: Option<Target>,
    in_sight: usize,
) -> View<'a> {
    let scale = window.scale_factor();
    let page = tabs.page();
    View {
        width: f64::from(window.inner_size().width) / scale,
        scale,
        theme,
        frame: window.frame.view(window, scale),
        tabs: views,
        has_tabs: tabs.side.get().is_none(),
        active: tabs.active_index(),
        in_sight,
        can_go_back: page.is_some() && tabs.can_step(false),
        can_go_forward: page.is_some() && tabs.can_step(true),
        address,
        is_address_focused,
        site,
        shield,
        update,
        focus,
        downloads,
        extensions,
        profile,
        bookmarks: bookmarks.filter(|_| tabs.shows_bookmarks.get()),
        capture,
        is_bookmarked,
        film: tabs.film(),
        has_map: !private::is_private() && page.is_some_and(|page| tabs.has_map(&page)),
        reader: tabs.reader(),
        drop,
        hovered,
    }
}

/// Starts what all windows share. `files` is the folder of the browser.
fn start_engine(
    waker: &Waker,
    options: &Options,
    files: &Option<PathBuf>,
    settings: &Settings,
    extensions: Rc<Extensions>,
    text_size: Rc<TextSize>,
    system_theme: SystemTheme,
) -> Result<Rc<Shared>, Box<dyn Error>> {
    // The same, if the browser may write there.
    let data = files.clone().filter(|_| !private::is_private());
    if let Some(data) = &data {
        crashes::note_in(data.join(crashes::FILE), &updates::name_of_this_version());
    }
    spelling::start(files.clone(), data.is_some(), settings.spelling_language());
    let list_folders = Folders::new(files.as_deref());
    address::set_search(settings.search.clone());
    let ad_blocker = Arc::new(AdBlocker::default());
    ad_blocker.choose(
        settings.ad_blocking.unwrap_or(true) && !options.allow_ads,
        settings.ads_allowed_on.iter().cloned(),
    );
    // While the engine starts.
    lists::load(&ad_blocker, &list_folders);
    if let Some(data) = &data {
        sign_ins::remove(data);
    }
    // Cookies, what sites store, and downloaded files.
    let profile = data.as_ref().map(|data| data.join("profile"));
    let is_new = profile.as_ref().is_some_and(|profile| !profile.exists());
    if let Some(profile) = &profile {
        std::fs::create_dir_all(profile)
            .map_err(|error| format!("could not make {}: {error}", profile.display()))?;
    }
    // What is in it is for no one else who uses this computer. Windows takes care of that.
    #[cfg(unix)]
    if let Some(data) = &data {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o700));
    }
    let history = files.as_ref().map(|files| {
        let waker = waker.clone();
        let path = files.join("history.redb");
        Rc::new(RefCell::new(History::open(path, move || waker.wake())))
    });
    if let Some(history) = &history {
        extensions.set_history(Rc::new(Past(history.clone())));
    }
    if let Some(profile) = &profile {
        for earlier in EARLIER_DISK_CACHES {
            sanderling_store::earlier::delete(&profile.join(earlier));
        }
    }
    let disk_cache = profile.as_ref().map(|profile| profile.join(DISK_CACHE));
    let disk_cache = disk_cache.as_ref().and_then(|path| path.to_str());

    let has_webgl = cfg!(feature = "webgl") && settings.webgl.unwrap_or(true);
    if let Some(profile) = &profile {
        crate::capture::keep_names_in(profile.clone());
    }
    crate::capture::prepare_echo();
    // Private windows are a process of their own.
    if private::is_private() || !settings.guess_links.unwrap_or(true) {
        net::link_guesses::turn_off();
    }
    #[cfg(not(windows))]
    passkeys::start();
    sanderling_media::set_hardware_decoding(settings.hardware_decoding.unwrap_or(true));
    if private::is_private() || !settings.machine_code.unwrap_or(true) {
        servo::turn_off_stored_machine_code();
    }
    crate::appearance::read_reduced_motion();
    touching::look_for_touch_screen();
    // Not for measurements of a single page and agents: their profile goes with them.
    if let Some(profile) = profile.as_ref().filter(|_| !private::is_private()) {
        keep_machine_code(profile, &settings);
    }
    if std::env::var_os("SANDERLING_MACHINE_CODE_COUNTS").is_some() {
        servo::count_machine_code();
    }
    let preferences = Preferences {
        network_http_disk_cache: disk_cache.unwrap_or_default().to_owned(),
        network_http_disk_cache_size: DISK_CACHE_SIZE,
        // Not for measurements, nor for agents, which start the engine elsewhere: nobody would
        // expect the window of Windows.
        dom_credential_management_enabled: !options.measure && sanderling_passkeys::is_available(),
        // Nothing comes of it before a screen reader asks.
        accessibility_enabled: true,
        dom_webgpu_enabled: sanderling::engine::has_webgpu(settings.webgpu),
        ..sanderling::engine::preferences(has_webgl)
    };
    let engine_options = Opts {
        config_dir: profile,
        multiprocess: has_sandbox(),
        // An error in one page must not end the browser.
        hard_fail: false,
        ..Opts::default()
    };
    let folder = settings.downloads.clone().or_else(downloads::folder);
    let downloads = folder
        .filter(|_| !options.is_hidden())
        .map(|folder| Downloads::new(folder, Arc::new(waker.clone())));
    if let Some(downloads) = &downloads {
        net::download::set_download_handler(Some(Arc::new(downloads.clone())));
        extensions.set_downloads(downloads.clone());
    }
    extensions.set_waker(Arc::new(waker.clone()));
    extensions.set_ad_blocker(ad_blocker.clone());
    extensions.set_local_network(&settings.local_network_allowed_on);
    let proxies = proxies(
        &preferences,
        settings.system_proxy.unwrap_or(true),
        extensions.local_host_allower(),
    );
    proxies.set_waker(waker.clone_box());
    crate::start_page::film::set_waker(waker.clone_box());
    if private::is_private()
        && let Some(files) = &files
    {
        // The normal windows' extensions say which.
        proxies.choose_from(files.join("extensions").join(PROXY_FILE));
    }
    extensions.set_proxies(proxies.clone());
    proxies.use_for_all();
    ad_blocker.set_waker(waker.clone_box());
    servo::page_filter::set(Some(ad_blocker.clone()));
    // A site that is opened next need not wait until a process has started.
    servo::KEEPS_SPARE_PROCESS.store(true, Ordering::Relaxed);
    let _ = servo::KEEP_SCREEN_ON.set(crate::awake::keep_screen_on);
    let push_relay = push::relay(private::is_private());
    servo::HAS_PUSH.store(push_relay.is_some(), Ordering::Relaxed);
    let mut protocols = extensions.protocols();
    let (settings_page, questions) = SettingsPage::new(waker.clone_box(), ad_blocker.clone());
    if protocols.register(page::SCHEME, settings_page).is_err() {
        unreachable!("the scheme is allowed and there is no other handler");
    }
    let servo = ServoBuilder::default()
        .opts(engine_options)
        .preferences(preferences)
        .event_loop_waker(waker.clone_box())
        .protocol_registry(protocols)
        .build();
    servo.setup_logging();
    ad_blocker.maps.set_up(servo.network_manager().downloader(), shared_folder().ok());
    locating::prepare(waker.clone());
    let notifications = Rc::new(WebNotifications::new(
        std::env::temp_dir().join("sanderling-notifications"),
        waker.clone_box(),
        |origin| {
            let stored = crate::permissions::stored();
            stored.of_origin(origin, Kind::Notifications) == Some(true)
        },
    ));
    let push = Rc::new(Push::new(
        push_relay,
        data.as_ref().map(|data| data.join("push.json")),
        servo.network_manager().downloader(),
        waker.clone_box(),
    ));
    servo.set_delegate(Rc::new(ForWorkers(notifications.clone(), push.clone())));
    servo.keep_left_pages_for(KEEP_LEFT_PAGES_FOR);
    servo.turn_privacy_control(settings.privacy_control.unwrap_or(true));
    proxies.set_downloader(servo.network_manager().downloader());
    // The normal windows see to it.
    let (mut updates, mut usage) = (None, None);
    let mut news = None;
    let mut extension_updates = None;
    if data.is_some() {
        let downloader = servo.network_manager().downloader();
        lists::keep_up_to_date(&ad_blocker, list_folders.clone(), downloader.clone());
        let is_on = settings.updates.unwrap_or(true);
        if options.is_plain() {
            // The computer is counted, and the user told, once for all profiles.
            let shared = shared_folder()?;
            let is_new = is_new && profiles::current() == profiles::MAIN;
            // Also when nobody wants to see it, or all of it would come once somebody does.
            news = updates::released_version()
                .and_then(|version| whats_new::after_update(&shared, is_new, &version))
                .filter(|_| settings.whats_new.unwrap_or(true));
            let is_on = settings.usage_report.unwrap_or(true);
            usage = Usage::start(is_on, is_new, &shared, downloader.clone());
        }
        let get = store_getter(downloader.clone());
        let is_extension_on = settings.extension_updates.unwrap_or(true);
        extension_updates =
            Some(Updater::start(&extensions, is_extension_on, get, waker.clone_box()));
        updates = Updates::start(is_on, downloader, waker.clone_box());
    }

    let voice = files.as_deref().map(|files| {
        let downloader = servo.network_manager().downloader();
        reading_aloud::voice(files, downloader, waker.clone_box())
    });
    let avatars = files.is_some().then(|| {
        let downloader = servo.network_manager().downloader();
        let shared = shared_folder()?;
        Ok::<_, Box<dyn Error>>(Avatars::new(&shared, reading_aloud::fetch(downloader)))
    });
    let avatars = avatars.transpose()?;
    let content = Rc::new(UserContentManager::new(&servo));
    extensions.install(&content)?;
    // Private windows have no data of their own, and never use a key.
    let own_key = (data.as_ref().filter(|_| !private::is_private()))
        .map(|data| OwnKey::new(data, proxies.clone(), waker.clone_box()));
    Ok(Rc::new(Shared {
        own_key,
        servo,
        extensions,
        proxies,
        proxy_script: RefCell::default(),
        content,
        ad_blocker,
        list_folders,
        notifications,
        push,
        downloads,
        history,
        voice,
        avatars,
        read_by: Cell::default(),
        book_read_by: Cell::default(),
        _in_use: match private::is_private() {
            true => updates::hold(),
            false => None,
        },
        text_size,
        system_theme,
        updates,
        extension_updates,
        usage,
        news: Cell::new(news),
        is_telling: Cell::default(),
        restart: RefCell::default(),
        windows: Rc::default(),
        wishes: RefCell::default(),
        closed: RefCell::default(),
        settings_from: Cell::default(),
        bookmarks_from: Cell::default(),
        problems: RefCell::default(),
        reading: RefCell::new(Reading::open(files.clone(), data.is_some())),
        questions,
        are_settings_stale: Cell::default(),
        // Private windows know nobody, and measurements should not have another page beside theirs.
        ahead: Rc::new(Ahead::new(settings.gmail_ahead && data.is_some() && !options.is_hidden())),
        // For the same reasons.
        prepares_pages: data.is_some()
            && (settings.prepare_pages && !options.is_hidden() || next_page::is_tested()),
        moves: Default::default(),
        travelling: Default::default(),
        focus: {
            let waker = waker.clone();
            let folder = data.as_ref().filter(|_| !options.is_hidden());
            let models = shared_folder().ok();
            Focus::new(folder.map(PathBuf::as_path), models.as_deref(), move || waker.wake())
        },
        ear: Ear::new(data.filter(|_| !options.is_hidden()).and(shared_folder().ok())),
    }))
}

/// Which proxies to use. See [`Proxies::new`] for `allow`.
pub fn proxies(
    preferences: &Preferences,
    follows_system: bool,
    allow: impl Fn(&str) + Send + Sync + 'static,
) -> Proxies {
    let all = std::env::var("all_proxy").or_else(|_| std::env::var("ALL_PROXY"));
    let variables = Rules::from_variables(
        &preferences.network_http_proxy_uri,
        &preferences.network_https_proxy_uri,
        &all.unwrap_or_default(),
        &preferences.network_http_no_proxy,
    );
    Proxies::new(variables, follows_system, allow)
}

/// Keeps machine code of sites on the disk, and deletes what there is if the user does not want that.
fn keep_machine_code(profile: &Path, settings: &Settings) {
    let folder = profile.join("machine-code");
    let kept = settings.machine_code_on_disk.unwrap_or(OnDisk::All);
    if kept == OnDisk::Nothing || !settings.machine_code.unwrap_or(true) || !has_sandbox() {
        let _ = std::fs::remove_dir_all(folder);
        return;
    }
    // An update can replace the program while it runs: then this is that of the new one, and the code
    // of this one is thrown away at the next start.
    let program = std::env::current_exe().and_then(std::fs::metadata);
    let Some(target) = js::machine_code_target() else {
        let _ = std::fs::remove_dir_all(folder);
        return;
    };
    let build = format!(
        "{} {} {:?} {target}",
        env!("SANDERLING_SOURCE_MARK"),
        env!("CARGO_PKG_VERSION"),
        program.ok().map(|file| (file.len(), file.modified().ok())),
    );
    let options = servo::MachineCodeOnDisk {
        folder,
        build: build.into_bytes(),
        budget: settings.machine_code_megabytes.unwrap_or(128) << 20,
        is_choosy: kept == OnDisk::Choosy,
    };
    if let Err(error) = servo::keep_machine_code_on_disk(options) {
        eprintln!("sanderling: could not keep machine code: {error}");
    }
}

/// Whether pages run in processes of their own, away from everything else. `SANDERLING_PROCESSES`
/// set to 0 or 1 wins over what the user has chosen. The choice also counts for measurements and agents, which
/// leave the user's other settings alone.
///
/// If the system does not allow the sandbox, this still says yes, and no page opens: see `no_sandbox`.
pub fn has_sandbox() -> bool {
    if let Ok(value) = std::env::var("SANDERLING_PROCESSES") {
        return value != "0";
    }
    let chosen = || Settings::load(&data_folder().ok()?)?.sandbox;
    cfg!(any(windows, target_os = "linux", target_os = "macos")) && chosen().unwrap_or(true)
}

fn servo_theme(theme: Theme) -> servo::Theme {
    match theme {
        Theme::Light => servo::Theme::Light,
        Theme::Dark => servo::Theme::Dark,
    }
}

/// The overlay of the active tab or of the side panel, if there is one.
fn overlay<'a>(overlays: &'a mut [Overlay], tabs: &Tabs) -> Option<&'a mut Overlay> {
    top_overlay(overlays, tabs).map(|index| &mut overlays[index])
}

/// Its place in the list. Messages of the page cannot hide the question whether to leave it.
fn top_overlay(overlays: &[Overlay], tabs: &Tabs) -> Option<usize> {
    let page = tabs.page().map(|page| page.id());
    let panel = tabs.panel_page.get();
    let is_here = |overlay: &Overlay| {
        overlay.page == page || overlay.page.is_some() && overlay.page == panel
    };
    let leaving = |overlay: &Overlay| is_here(overlay) && overlay.leaving().is_some();
    overlays.iter().rposition(leaving).or_else(|| overlays.iter().rposition(is_here))
}

/// Whether a key pastes into a text box.
fn is_paste(key: &Key, modifiers: ModifiersState) -> bool {
    match key {
        Key::Named(NamedKey::Insert) => modifiers.shift_key(),
        // AltGr counts as both on Windows, and types letters.
        Key::Character(key) => {
            keys::has_command(modifiers) && !modifiers.alt_key() && key.eq_ignore_ascii_case("v")
        }
        _ => false,
    }
}

/// Does what a key does in a text box. Returns whether the text has changed.
fn edit(field: &mut TextField, event: &KeyEvent, modifiers: ModifiersState) -> bool {
    if is_paste(&event.logical_key, modifiers) {
        return TextAction::Paste.apply(field);
    }
    let shift = modifiers.shift_key();
    // AltGr counts as both on Windows, and types letters.
    let is_command = keys::has_command(modifiers) && !modifiers.alt_key();
    let by_word = if cfg!(target_os = "macos") {
        modifiers.alt_key()
    } else {
        modifiers.control_key()
    };
    match &event.logical_key {
        Key::Named(NamedKey::Backspace) if cfg!(target_os = "macos") && is_command => {
            field.delete(Motion::Start);
        }
        Key::Named(NamedKey::Backspace) if by_word => field.delete(Motion::WordLeft),
        Key::Named(NamedKey::Backspace) => field.delete(Motion::Left),
        Key::Named(NamedKey::Insert) if is_command => return TextAction::Copy.apply(field),
        Key::Named(NamedKey::Delete) if shift && !by_word => return TextAction::Cut.apply(field),
        Key::Named(NamedKey::Delete) if by_word => field.delete(Motion::WordRight),
        Key::Named(NamedKey::Delete) => field.delete(Motion::Right),
        Key::Character(key) if is_command => match key.to_lowercase().as_str() {
            "a" => return TextAction::SelectAll.apply(field),
            "c" => return TextAction::Copy.apply(field),
            "x" => return TextAction::Cut.apply(field),
            "z" if shift => field.redo(),
            "z" => return TextAction::Undo.apply(field),
            "y" => field.redo(),
            _ => return false,
        },
        // As in every text box on a Mac.
        Key::Character(key) if !is_command && !keys::types_letters(modifiers) => {
            match key.as_str() {
                "a" => field.move_by(Motion::Start, false),
                "e" => field.move_by(Motion::End, false),
                "k" => {
                    field.delete(Motion::End);
                    return true;
                }
                _ => {}
            }
            return false;
        }
        Key::Named(key) if let Some(motion) = motion(*key, by_word, is_command) => {
            field.move_by(motion, shift);
            return false;
        }
        _ => match &event.text {
            Some(text) if !text.contains(char::is_control) => field.insert(text),
            _ => return false,
        },
    }
    true
}

/// What can be done with a text box, by keys or from a menu.
#[derive(Clone, Copy)]
enum TextAction {
    Undo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
}

impl TextAction {
    /// Returns whether the text has changed.
    fn apply(self, field: &mut TextField) -> bool {
        let is_selected = !field.selected().is_empty();
        match self {
            Self::Undo => field.undo(),
            Self::Cut if is_selected => {
                copy(&address::text_for_copying(field.selected()));
                field.delete(Motion::Left);
            }
            Self::Paste => field.insert(&pasted()),
            Self::Delete if is_selected => field.delete(Motion::Left),
            Self::Copy => {
                copy(&address::text_for_copying(field.selected()));
                return false;
            }
            Self::SelectAll => {
                field.select_all();
                return false;
            }
            Self::Cut | Self::Delete => return false,
        }
        true
    }
}

/// The text in the clipboard, or nothing.
fn pasted() -> String {
    let text = with_clipboard(Clipboard::get_text);
    text.unwrap_or_default().trim().to_owned()
}

fn copy(text: &str) {
    if !text.is_empty() {
        // Nothing can be done if another program holds on to the clipboard.
        with_clipboard(|clipboard| clipboard.set_text(text));
    }
}

/// Returns None if the clipboard cannot be used now.
fn with_clipboard<T>(act: impl FnOnce(&mut Clipboard) -> Result<T, arboard::Error>) -> Option<T> {
    thread_local! {
        /// On Linux, what was copied is gone as soon as this is dropped.
        static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
    }
    CLIPBOARD.with_borrow_mut(|clipboard| {
        if clipboard.is_none() {
            *clipboard = Clipboard::new().ok();
        }
        act(clipboard.as_mut()?).ok()
    })
}

fn motion(key: NamedKey, by_word: bool, is_command: bool) -> Option<Motion> {
    let to_end = cfg!(target_os = "macos") && is_command;
    Some(match key {
        NamedKey::ArrowLeft if to_end => Motion::Start,
        NamedKey::ArrowRight if to_end => Motion::End,
        NamedKey::ArrowLeft if by_word => Motion::WordLeft,
        NamedKey::ArrowRight if by_word => Motion::WordRight,
        NamedKey::ArrowLeft => Motion::Left,
        NamedKey::ArrowRight => Motion::Right,
        NamedKey::Home | NamedKey::ArrowUp => Motion::Start,
        NamedKey::End | NamedKey::ArrowDown => Motion::End,
        _ => return None,
    })
}

fn next_zoom(now: f32, larger: Option<bool>) -> f32 {
    let now = (now * 100.0).round();
    let next = match larger {
        Some(true) => ZOOM_STEPS.into_iter().find(|step| *step > now),
        Some(false) => ZOOM_STEPS.into_iter().rev().find(|step| *step < now),
        None => Some(100.0),
    };
    next.unwrap_or(now) / 100.0
}

/// A spot near the top left of the leftmost monitor. Fails if that is the main monitor,
/// so that a test window never lands where someone is working.
pub fn left_monitor_position(
    event_loop: &ActiveEventLoop,
) -> Result<PhysicalPosition<i32>, Box<dyn Error>> {
    let left = event_loop
        .available_monitors()
        .min_by_key(|monitor| monitor.position().x)
        .ok_or("no monitor found")?;
    if event_loop.primary_monitor().as_ref() == Some(&left) {
        return Err("there is no monitor to the left of the main one".into());
    }
    let corner = left.position();
    Ok(PhysicalPosition::new(corner.x + 40, corner.y + 40))
}

/// Whether these are the keys of a shortcut from an extension's manifest, such as `Alt+Shift+D`.
fn is_pressed(shortcut: &str, physical_key: PhysicalKey, modifiers: ModifiersState) -> bool {
    let PhysicalKey::Code(code) = physical_key else {
        return false;
    };
    let mut wanted = ModifiersState::empty();
    let mut wanted_key = "";
    for part in shortcut.split('+').map(str::trim) {
        match part {
            // This means the Command key on a Mac.
            "Ctrl" => wanted |= keys::COMMAND,
            "MacCtrl" => wanted |= ModifiersState::CONTROL,
            "Command" => wanted |= ModifiersState::SUPER,
            "Alt" => wanted |= ModifiersState::ALT,
            "Shift" => wanted |= ModifiersState::SHIFT,
            key => wanted_key = key,
        }
    }
    // Named after the key's place, so that Alt and Shift do not change it.
    let key = format!("{code:?}");
    let key = key
        .strip_prefix("Key")
        .or(key.strip_prefix("Digit"))
        .or(key.strip_prefix("Arrow"))
        .unwrap_or(&key);
    wanted == modifiers && wanted_key == key
}

fn digit(physical_key: PhysicalKey) -> Option<usize> {
    Some(match physical_key {
        PhysicalKey::Code(KeyCode::Digit1) => 1,
        PhysicalKey::Code(KeyCode::Digit2) => 2,
        PhysicalKey::Code(KeyCode::Digit3) => 3,
        PhysicalKey::Code(KeyCode::Digit4) => 4,
        PhysicalKey::Code(KeyCode::Digit5) => 5,
        PhysicalKey::Code(KeyCode::Digit6) => 6,
        PhysicalKey::Code(KeyCode::Digit7) => 7,
        PhysicalKey::Code(KeyCode::Digit8) => 8,
        PhysicalKey::Code(KeyCode::Digit9) => 9,
        _ => return None,
    })
}

/// Loads the given folders and, if `installed`, those that the user has added.
fn load_extensions(folders: &[PathBuf], installed: bool) -> Result<Extensions, Box<dyn Error>> {
    let language = sys_locale::get_locale().unwrap_or_else(|| "en-US".into());
    // Extensions run the same scripts at each start.
    js::keep_machine_code(data_folder()?.join("code"), "chrome-extension://");
    let extensions = Extensions::new(data_folder()?.join("extensions"), language.clone());
    for folder in folders {
        let extension = Extension::load(folder, &language)?;
        if !extension.unsupported.is_empty() {
            eprintln!(
                "sanderling: {} will not fully work. Sanderling does not support these parts yet: {}",
                extension.name,
                extension.unsupported.join(", ")
            );
        }
        extensions.add(extension)?;
    }
    if installed {
        extensions.load_installed(copied_extensions());
    }
    Ok(extensions)
}

/// Those in the folder `extensions` next to the program, and in the data folder.
fn copied_extensions() -> Vec<PathBuf> {
    let program = std::env::current_exe().ok();
    let program = program.and_then(|program| Some(program.parent()?.to_owned()));
    // Where a package manager has put the program, users cannot add any.
    let data = if cfg!(unix) { data_folder().ok() } else { None };
    let mut folders: Vec<_> = [program, data]
        .into_iter()
        .flatten()
        .filter_map(|folder| folder.join("extensions").read_dir().ok())
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|folder| folder.join("manifest.json").is_file())
        .collect();
    folders.sort();
    folders
}

/// Where Sanderling keeps its own files for this user and the profile of this process.
pub fn data_folder() -> Result<PathBuf, Box<dyn Error>> {
    shared_folder().map(profiles::current_folder)
}

/// The same for what all profiles share, such as updates. It is also the folder of the first one.
pub fn shared_folder() -> Result<PathBuf, Box<dyn Error>> {
    let folder = |variable| std::env::var_os(variable).map(PathBuf::from);
    if cfg!(windows) {
        folder("LOCALAPPDATA").map(|folder| folder.join(NAME))
    } else if cfg!(target_os = "macos") {
        folder("HOME").map(|home| home.join("Library/Application Support").join(NAME))
    } else {
        folder("XDG_DATA_HOME")
            .or_else(|| Some(folder("HOME")?.join(".local/share")))
            .map(|folder| folder.join("sanderling"))
    }
    .ok_or_else(|| "there is no folder for Sanderling's files".into())
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zooming() {
        assert_eq!(next_zoom(1.0, Some(true)), 1.1);
        assert_eq!(next_zoom(1.1, Some(false)), 1.0);
        assert_eq!(next_zoom(0.67, Some(true)), 0.75);
        assert_eq!(next_zoom(4.0, Some(true)), 5.0);
        assert_eq!(next_zoom(5.0, Some(true)), 5.0);
        assert_eq!(next_zoom(2.5, None), 1.0);
    }
}

/// The history, for extensions.
struct Past(Rc<RefCell<History>>);

impl sanderling::extensions::Past for Past {
    fn favorites(&self, count: usize) -> Vec<(String, String)> {
        let pages = self.0.borrow().favorites(count).into_iter();
        pages.map(|page| (page.url, page.title)).collect()
    }

    fn clear(&self, last: Option<Duration>) {
        self.0.borrow_mut().clear(last);
    }

    fn find(&self, query: PastQuery, answer: Sender<Vec<Visited>>) {
        self.0.borrow().find(query, answer);
    }

    fn visits(&self, url: &str, answer: Sender<Vec<i64>>) {
        self.0.borrow().find_visits(url, answer);
    }

    fn add(&self, url: &Url) {
        self.0.borrow_mut().visit(url, "", "", false);
    }

    fn forget(&self, url: &str) {
        self.0.borrow_mut().forget(url);
    }

    fn forget_between(&self, from: i64, to: i64) {
        self.0.borrow_mut().forget_between(from, to);
    }
}
