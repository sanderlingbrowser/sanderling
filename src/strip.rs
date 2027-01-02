//! The top of the window: tabs, buttons and the address bar.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use servo::WindowRenderingContext;
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Affine, BezPath, Circle, Point, Rect, RoundedRect, Vec2};
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::capture_sign::{self, CaptureSign, dot_color};
use crate::frame::FrameView;
use crate::mood::{self, look::Look};
use crate::profiles::About;
use crate::tab_color::{self, TabColor};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;

/// Sizes are in pixels of a screen without scaling, up to where something is drawn.
pub const BOOKMARKS_HEIGHT: f64 = 30.0;
/// The height without the bookmarks. The tabs can also be at the side.
pub const fn height(has_tabs: bool) -> f64 {
    BAR_HEIGHT + if has_tabs { TABS_HEIGHT } else { 0.0 }
}
pub const TABS_HEIGHT: f64 = 40.0;
const BAR_HEIGHT: f64 = 40.0;
/// How far the tabs stay away from the top of the window and from the bar.
const TAB_GAP: f64 = 6.0;
/// How round a tab is.
const TAB_RADIUS: f64 = 8.0;
/// How round the bar is where it meets the tabs.
const BAR_RADIUS: f64 = 10.0;
/// The width of a button for the window. The same as in Windows.
const WINDOW_BUTTON: f64 = 46.0;
/// What always stays free next to them, for moving the window.
const HANDLE: f64 = 40.0;
const MARGIN: f64 = 8.0;
const WIDEST_TAB: f64 = 220.0;
const NARROWEST_TAB: f64 = 44.0;
/// Pinned tabs have only an icon.
const PINNED_TAB: f64 = 44.0;
const BUTTON: f64 = 32.0;
/// The circle of a profile on its button.
const AVATAR: f64 = 22.0;
const CLOSE: f64 = 20.0;
const STAR: f64 = 24.0;
/// The widest that the name of a bookmark gets.
const WIDEST_NAME: f64 = 150.0;
const BOOKMARK_PADDING: f64 = 8.0;
/// The space between the icon of a bookmark and its name.
const ICON_GAP: f64 = 6.0;
const MORE: f64 = 26.0;
pub const ICON: f64 = 16.0;
pub const TEXT_SIZE: f64 = 13.0;
const BOOKMARK_TEXT: f64 = 12.0;
/// What the bar says without any bookmarks.
const HINT: &str = "To keep a page here, click the star in the address bar. To import from Brave or Chrome, click here.";
/// The same in a private window, which has no import.
const PRIVATE_HINT: &str = "To keep a page here, click the star in the address bar.";

pub struct Colors {
    pub back: Color,
    /// The same where what is behind the window shows through.
    pub clear_back: Color,
    pub front: Color,
    pub field: Color,
    pub hover: Color,
    pub text: Color,
    pub faint: Color,
    pub accent: Color,
    pub selection: Color,
    /// Behind the active tab, where `front` is too close to `back` to be seen at a glance.
    pub active: Option<Color>,
    /// Those that a double click gives to a tab.
    pub tabs: &'static [Color; tab_color::COUNT],
}

/// Windows blends what shows through with light or dark by itself. macOS only blurs it, so more of
/// our own colour has to make sure that the names of the tabs can be read.
const IS_MAC: bool = cfg!(target_os = "macos");

const LIGHT: Colors = Colors {
    back: Color::from_rgb8(0xdf, 0xe1, 0xe6),
    clear_back: Color::from_rgba8(0xdf, 0xe1, 0xe6, if IS_MAC { 0xd0 } else { 0x80 }),
    front: Color::from_rgb8(0xfa, 0xfa, 0xfc),
    field: Color::from_rgb8(0xea, 0xec, 0xf0),
    hover: Color::from_rgba8(0, 0, 0, 0x14),
    text: Color::from_rgb8(0x1d, 0x1f, 0x25),
    faint: Color::from_rgb8(0x5a, 0x5f, 0x69),
    accent: Color::from_rgb8(0xc0, 0x3c, 0x13),
    selection: Color::from_rgb8(0xf8, 0xc9, 0xb5),
    active: None,
    tabs: &tab_color::LIGHT,
};

const DARK: Colors = Colors {
    back: Color::from_rgb8(0x17, 0x18, 0x1c),
    clear_back: Color::from_rgba8(0x0c, 0x0d, 0x10, if IS_MAC { 0xb0 } else { 0x80 }),
    front: Color::from_rgb8(0x2a, 0x2c, 0x33),
    field: Color::from_rgb8(0x1b, 0x1c, 0x21),
    hover: Color::from_rgba8(0xff, 0xff, 0xff, 0x1c),
    text: Color::from_rgb8(0xe9, 0xea, 0xee),
    faint: Color::from_rgb8(0x9a, 0x9e, 0xa9),
    accent: Color::from_rgb8(0xff, 0x7a, 0x4a),
    selection: Color::from_rgb8(0x7a, 0x3a, 0x22),
    active: Some(Color::from_rgb8(0xb0, 0x43, 0x1c)),
    tabs: &tab_color::DARK,
};

/// For private windows, whatever the system's theme is, so that nobody takes one for another.
const PRIVATE: Colors = Colors {
    back: Color::from_rgb8(0x1f, 0x14, 0x38),
    clear_back: Color::from_rgba8(0x1f, 0x14, 0x38, 0xb0),
    front: Color::from_rgb8(0x35, 0x24, 0x5c),
    field: Color::from_rgb8(0x25, 0x18, 0x43),
    hover: Color::from_rgba8(0xff, 0xff, 0xff, 0x1c),
    text: Color::from_rgb8(0xf0, 0xec, 0xf9),
    faint: Color::from_rgb8(0xae, 0xa2, 0xca),
    accent: Color::from_rgb8(0xb7, 0x9c, 0xff),
    selection: Color::from_rgb8(0x5d, 0x43, 0x9c),
    active: Some(Color::from_rgb8(0x74, 0x50, 0xcf)),
    tabs: &tab_color::DARK,
};

pub fn colors(theme: Theme) -> &'static Colors {
    match theme {
        _ if crate::private::is_private() => &PRIVATE,
        theme => match mood::colours() {
            Some(colors) => &colors[usize::from(theme == Theme::Dark)],
            None if theme == Theme::Light => &LIGHT,
            None => &DARK,
        },
    }
}

/// The light and the dark colours with the light of a scene on them.
pub fn tinted(look: &Look) -> [Colors; 2] {
    // The sky, and never so much as to become that of a private window.
    let sky = mix(opaque(look.high()), opaque(look.low()), 0.45);
    let tint = not_private(vivid(sky, 0.55));
    let accent = not_private(vivid(mix(opaque(look.sun()), sky, 0.35), 0.75));
    let colors = |base: &Colors, strength: f32| {
        let tinted = |color: Color, part| mix(color, tint.with_alpha(color.components[3]), part * strength);
        // A strong tint can take contrast away, then there is less of it.
        let under = |color: Color, part: f32| {
            let weaker = (0..10).map(|step| tinted(color, part * (1.0 - step as f32 / 10.0)));
            let can_be_read = |back: &Color| contrast(base.faint, *back) > 4.6 && contrast(base.text, *back) > 7.0;
            weaker.into_iter().find(can_be_read).unwrap_or(color)
        };
        let front = under(base.front, 0.35);
        // Lighter or darker until it can be read.
        let end = if light(front) > 0.3 { Color::BLACK } else { Color::WHITE };
        let steps = (0..=20).map(|step| mix(accent, end, step as f32 / 20.0));
        let accent = steps.into_iter().find(|accent| contrast(*accent, front) > 5.0).unwrap_or(base.accent);
        // As bright as the title on it allows.
        let active = base.active.map(|active| {
            let steps = (0..=40).map(|step| mix(accent, Color::BLACK, step as f32 / 40.0));
            let can_be_read = |back: &Color| contrast(base.text, *back) > 4.6;
            steps.into_iter().find(can_be_read).unwrap_or(active)
        });
        // Less tint if the active tab would be too close to it.
        let backs = (0..=10).map(|step| under(base.back, 1.0 - step as f32 / 10.0));
        let stands_out = |back: &Color| active.is_none_or(|active| contrast(active, *back) > 2.8);
        let back = backs.into_iter().find(stands_out).unwrap_or(base.back);
        Colors {
            back,
            clear_back: tinted(base.clear_back, 1.0),
            front,
            field: under(base.field, 0.6),
            hover: base.hover,
            text: base.text,
            faint: base.faint,
            accent,
            selection: mix(front, accent, 0.28),
            active,
            tabs: base.tabs,
        }
    };
    [colors(&LIGHT, 0.22), colors(&DARK, 0.4)]
}

fn opaque([red, green, blue]: [f32; 3]) -> Color {
    Color::new([red, green, blue, 1.0])
}

/// The same hue, and as strong as this.
fn vivid(color: Color, strength: f32) -> Color {
    let [red, green, blue, alpha] = color.components;
    let (least, most) = (red.min(green).min(blue), red.max(green).max(blue));
    let range = (most - least).max(0.001);
    // A grey stays one.
    let strength = strength * (range / 0.08).min(1.0);
    let part = |part: f32| 0.75 * (1.0 - strength * (most - part) / range);
    Color::new([part(red), part(green), part(blue), alpha])
}

/// Purple is the sign of private windows. It becomes blue, or pink.
fn not_private(color: Color) -> Color {
    let [red, green, blue, alpha] = color.components;
    let is_purple = blue > green && red > green && red < blue * 1.15;
    match is_purple {
        true if red < blue * 0.85 => Color::new([green, (red + green) / 2.0, blue, alpha]),
        true => Color::new([blue.max(red), green, (green + blue) / 2.0, alpha]),
        false => color,
    }
}

/// How light a colour is to the eye, as WCAG counts it.
fn light(color: Color) -> f32 {
    let [red, green, blue, _] = color.components.map(|part| match part {
        part if part <= 0.04045 => part / 12.92,
        part => ((part + 0.055) / 1.055).powf(2.4),
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// From 1 to 21, as WCAG counts it.
fn contrast(one: Color, two: Color) -> f32 {
    let (one, two) = (light(one) + 0.05, light(two) + 0.05);
    (one / two).max(two / one)
}

impl Colors {
    /// What is behind the tabs.
    pub fn behind_tabs(&self, is_clear: bool) -> Color {
        if is_clear { self.clear_back } else { self.back }
    }
}

/// Something on the strip that can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Tab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    /// Stops while the page loads.
    Reload,
    Address,
    /// The button for what the page's site may do, in the address bar.
    Site,
    /// The button of the ad blocker.
    Shield,
    /// Shows when there is something to do about updates.
    Update,
    /// Shows while the user wants to keep to one thing.
    Focus,
    Downloads,
    Extension(usize),
    /// The circle of the profile. Shows if there is more than one.
    Profile,
    /// The button at the right end, for everything else.
    Menu,
    Star,
    /// Puts the film of the page into the small window, or back.
    Film,
    /// Walks in the map of the page.
    Map,
    /// Shows the story of the page as a book, or the page again.
    Reader,
    /// By its place on the bar.
    Bookmark(usize),
    /// The button for those that do not fit.
    MoreBookmarks,
    OtherBookmarks,
    /// The rest of the bar.
    BookmarksBar,
    /// The sign that a page uses a camera, a microphone or a screen.
    Capture,
    /// The button on it.
    StopCapture,
    /// Folds the list of tabs at the side.
    SideToggle,
    /// The edge of that list, for making it wider.
    SideEdge,
    /// The rest of it.
    Side,
    Minimize,
    /// Also makes the window as it was before.
    Maximize,
    CloseWindow,
}

/// What tabs have in common that an extension has put together.
#[derive(Clone, PartialEq)]
pub struct TabGroup {
    pub title: String,
    /// None for grey.
    pub color: Option<TabColor>,
}

#[derive(Clone)]
pub struct TabView {
    pub title: String,
    pub icon: Option<Arc<Pixmap>>,
    pub color: Option<TabColor>,
    pub group: Option<TabGroup>,
    pub is_loading: bool,
    /// Whether the button for loading it again stops that instead.
    pub can_stop: bool,
    /// How far along the line under the address bar is, from 0 to 1.
    pub progress: f64,
    pub is_pinned: bool,
    /// Whether something has happened there that the user has not seen.
    pub has_news: bool,
    /// Whether it uses a camera, a microphone or a screen.
    pub is_capturing: bool,
    /// Whether an extension has its sound or picture.
    pub is_captured: bool,
}

impl PartialEq for TabView {
    fn eq(&self, other: &Self) -> bool {
        let is_same_icon = match (&self.icon, &other.icon) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            (None, None) => true,
            _ => false,
        };
        is_same_icon
            && self.color == other.color
            && self.group == other.group
            && self.is_loading == other.is_loading
            && self.title == other.title
            && self.is_pinned == other.is_pinned
            && self.is_captured == other.is_captured
            && self.has_news == other.has_news
            && self.is_capturing == other.is_capturing
    }
}

/// The button of an extension.
pub struct ButtonView {
    pub title: String,
    pub icon: Option<Arc<Pixmap>>,
    /// A few letters or digits over the icon.
    pub badge: String,
    pub badge_color: Option<Color>,
    pub is_enabled: bool,
}

/// The button for what the page's site may do.
#[derive(Clone, Copy)]
pub struct SiteView {
    /// Whether it is being told where the user is.
    pub is_located: bool,
}

/// The button of the ad blocker.
#[derive(Clone, Copy)]
pub struct ShieldView {
    /// Whether ads are blocked on this page.
    pub is_on: bool,
    /// How many requests of the page were blocked.
    pub blocked: usize,
    /// How many windows it may not open.
    pub pop_ups: usize,
}

/// What the button for updates says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UpdateView {
    /// A new version is in place and needs a restart.
    Ready,
    /// The same, and it closes a hole.
    Urgent,
    /// There has been no news for weeks.
    Blocked,
}

impl UpdateView {
    /// The label, and how wide the button is.
    pub fn label(self) -> (&'static str, f64) {
        match self {
            Self::Ready => ("Update", 64.0),
            Self::Urgent => ("Security update", 116.0),
            Self::Blocked => ("No updates", 88.0),
        }
    }
}

/// The button of the focus mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusView {
    /// Since it has begun, or until the break ends.
    pub minutes: u64,
    pub is_break: bool,
}

impl FocusView {
    pub const WIDTH: f64 = 100.0;
    /// On a narrow window there is only a dot.
    pub const NARROW: f64 = 28.0;

    pub fn label(self) -> String {
        if self.minutes == 0 {
            return "Focusing".into();
        }
        let (minutes, hours) = (self.minutes % 60, self.minutes / 60);
        let time = match hours {
            0 => format!("{minutes} min"),
            _ => format!("{hours} h {minutes:02}"),
        };
        format!("{} {time}", if self.is_break { "Break" } else { "Focus" })
    }
}

/// The button for downloads.
#[derive(Clone, Copy)]
pub struct DownloadsView {
    pub is_running: bool,
    /// From 0 to 1, if that is known.
    pub progress: Option<f64>,
}

/// All that the strip shows.
pub struct View<'a> {
    pub width: f64,
    pub scale: f64,
    pub theme: Theme,
    pub frame: FrameView,
    pub tabs: &'a [TabView],
    /// Whether the tabs are here, and not at the side.
    pub has_tabs: bool,
    pub active: usize,
    /// The tab that has to show: the one that the keys go to, or the active one.
    pub in_sight: usize,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub address: &'a TextField,
    pub is_address_focused: bool,
    /// None for pages without a site.
    pub site: Option<SiteView>,
    pub shield: ShieldView,
    pub update: Option<UpdateView>,
    pub focus: Option<FocusView>,
    /// None until something has been downloaded.
    pub downloads: Option<DownloadsView>,
    /// The buttons of the extensions, in order.
    pub extensions: &'a [ButtonView],
    /// None if there is only one profile.
    pub profile: Option<&'a About>,
    /// None if the bar does not show.
    pub bookmarks: Option<&'a BookmarksView>,
    pub capture: Option<&'a CaptureSign>,
    /// Whether the page is a bookmark. None if it cannot be one.
    pub is_bookmarked: Option<bool>,
    /// Whether the page's film is in the small window. None if it has no film.
    pub film: Option<bool>,
    /// Whether the page shows a map that one can walk in.
    pub has_map: bool,
    /// Whether this is the book. None if the page has no story.
    pub reader: Option<bool>,
    /// Where a bookmark goes if the mouse lets go of it now.
    pub drop: Option<DropPlace>,
    pub hovered: Option<Target>,
}

/// A bookmark or a folder on the bar.
pub struct BookmarkView {
    name: Line,
    pub icon: Option<Arc<Pixmap>>,
    pub is_folder: bool,
    width: f64,
}

impl BookmarkView {
    pub fn new(
        name: &str,
        icon: Option<Arc<Pixmap>>,
        is_folder: bool,
        fonts: &mut Fonts,
        scale: f64,
    ) -> Self {
        // More never fits.
        let name: String = name.trim().chars().take(100).collect();
        let name = fonts.line(&name, (BOOKMARK_TEXT * scale) as f32);
        let text = (f64::from(name.width) / scale).min(WIDEST_NAME);
        let gap = if text > 0.0 { ICON_GAP } else { 0.0 };
        Self {
            name,
            icon,
            is_folder,
            width: (2.0 * BOOKMARK_PADDING + ICON + gap + text).ceil(),
        }
    }
}

impl BookmarkView {
    pub fn name(&self) -> &str {
        &self.name.text
    }
}

#[derive(Default)]
pub struct BookmarksView {
    /// Those that can fit on the widest window.
    pub items: Vec<BookmarkView>,
    /// Whether there are others.
    pub has_more: bool,
    /// The folder at the right end.
    pub other: Option<BookmarkView>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropPlace {
    Before(usize),
    Into(usize),
    IntoOther,
}

/// What there is to place.
#[derive(Default)]
struct Parts<'a> {
    width: f64,
    frame: FrameView,
    /// None if they are at the side.
    tabs: Option<usize>,
    /// How many of them are pinned.
    pinned: usize,
    active: usize,
    update: Option<UpdateView>,
    has_focus: bool,
    has_downloads: bool,
    extensions: usize,
    has_profile: bool,
    has_site: bool,
    has_star: bool,
    has_film: bool,
    has_map: bool,
    has_reader: bool,
    bookmarks: Option<&'a BookmarksView>,
    /// How wide the button is that stops cameras and such.
    capture: Option<f64>,
}

/// Where everything is.
struct Layout {
    /// The bottom of the address bar.
    bottom: f64,
    /// For making the window small, large, and closing it. They are in the highest row.
    window_buttons: Option<[Rect; 3]>,
    tabs: Vec<(usize, Rect)>,
    /// How far up a click still is on the tabs. In a window as large as the screen that is the
    /// edge of the screen, where the mouse gets without aiming.
    tabs_top: f64,
    new_tab: Option<Rect>,
    back: Rect,
    forward: Rect,
    reload: Rect,
    address: Rect,
    /// The button at the left end of the address bar.
    site: Option<Rect>,
    star: Option<Rect>,
    film: Option<Rect>,
    map: Option<Rect>,
    reader: Option<Rect>,
    update: Option<Rect>,
    focus: Option<Rect>,
    shield: Rect,
    downloads: Option<Rect>,
    extensions: Vec<Rect>,
    profile: Option<Rect>,
    menu: Rect,
    /// The bar with all the bookmarks.
    bar: Option<Rect>,
    bookmarks: Vec<Rect>,
    more: Option<Rect>,
    other: Option<Rect>,
    /// The sign about cameras and such, and the button on it.
    capture: Option<(Rect, Rect)>,
}

impl Layout {
    fn new(parts: &Parts) -> Self {
        let &Parts {
            width,
            frame,
            tabs,
            pinned,
            active,
            update,
            has_focus,
            has_downloads,
            extensions,
            has_profile,
            ..
        } = parts;
        let has_tabs = tabs.is_some();
        let tabs = tabs.unwrap_or(0);
        let height = height(has_tabs);
        // The highest row of the strip has the window's buttons at its ends.
        let buttons = match frame.has_buttons {
            true => 3.0 * WINDOW_BUTTON,
            false => 0.0,
        };
        let is_own = frame.has_buttons || frame.left > 0.0;
        let taken = buttons + if is_own { HANDLE } else { 0.0 };
        let top_row = if has_tabs { TABS_HEIGHT } else { BAR_HEIGHT };
        let window_buttons = frame.has_buttons.then(|| {
            [3.0, 2.0, 1.0].map(|place| {
                let left = width - place * WINDOW_BUTTON;
                Rect::new(left, 0.0, left + WINDOW_BUTTON, top_row)
            })
        });
        let (tabs_left, tabs_taken, bar_left, bar_right) = match has_tabs {
            true => (MARGIN + frame.left, taken, MARGIN, width - MARGIN),
            false => (MARGIN, 0.0, MARGIN + frame.left, width - MARGIN - taken),
        };
        let room = width - tabs_left - 2.0 * MARGIN - BUTTON - tabs_taken;
        let room = room.max(NARROWEST_TAB);
        let pinned = pinned.min(tabs);
        let others = tabs - pinned;
        // One of the others always has room.
        let kept = if others > 0 { NARROWEST_TAB } else { 0.0 };
        let pinned_room = ((room - kept) / PINNED_TAB + 0.001) as usize;
        let pinned_shown = match pinned {
            0 => 0..0,
            _ => shown_tabs(pinned, active.min(pinned - 1), pinned_room),
        };
        let room = (room - pinned_shown.len() as f64 * PINNED_TAB).max(NARROWEST_TAB);
        let tab_width = (room / others.max(1) as f64).clamp(NARROWEST_TAB, WIDEST_TAB);
        let shown = match others {
            0 => 0..0,
            _ => shown_tabs(
                others,
                active.saturating_sub(pinned),
                (room / tab_width + 0.001) as usize,
            ),
        };
        let mut left = tabs_left;
        let mut place = |tab, width: f64| {
            let place = Rect::new(left, TAB_GAP, left + width - 4.0, TABS_HEIGHT - TAB_GAP);
            left += width;
            (tab, place)
        };
        let mut tabs: Vec<_> = pinned_shown.map(|tab| place(tab, PINNED_TAB)).collect();
        tabs.extend(shown.map(|tab| place(pinned + tab, tab_width)));
        let button = |left: f64, middle: f64| {
            Rect::from_center_size((left + BUTTON / 2.0, middle), (BUTTON, BUTTON - 4.0))
        };
        let middle = height - BAR_HEIGHT / 2.0;
        let after_tabs = tabs.last().map_or(tabs_left, |(_, tab)| tab.x1 + 4.0);
        let menu_left = bar_right - BUTTON;
        let profile_left = menu_left - if has_profile { BUTTON } else { 0.0 };
        let extensions_left = profile_left - extensions as f64 * BUTTON;
        let downloads_left = extensions_left - if has_downloads { BUTTON } else { 0.0 };
        let address_left = bar_left + 0.5 * MARGIN + 3.0 * BUTTON;
        let shield_left = downloads_left - BUTTON;
        // On a narrow window the address matters more. The menu of the address bar has it too.
        let update = update
            .map(|update| update.label().1)
            .filter(|label| shield_left - address_left - label > 160.0)
            .map(|label| {
                let left = shield_left - 4.0 - label;
                Rect::new(left, middle - 12.0, left + label, middle + 12.0)
            });
        let after_focus = update.map_or(shield_left, |update| update.x0 - 2.0);
        // Always there, because someone who forgets that it is on wonders about the questions.
        let focus = has_focus.then(|| {
            let width = match after_focus - address_left - FocusView::WIDTH > 180.0 {
                true => FocusView::WIDTH,
                false => FocusView::NARROW,
            };
            let left = (after_focus - 4.0 - width).max(address_left + 1.0);
            Rect::new(left, middle - 12.0, left + width, middle + 12.0)
        });
        let address_end = focus.map_or(after_focus, |focus| focus.x0 - 2.0);
        let address_right = (address_end - MARGIN / 2.0).max(address_left + 1.0);
        let address = Rect::new(address_left, middle - 15.0, address_right, middle + 15.0);
        let has_star = parts.has_star && address.width() > 120.0;
        let has_site = parts.has_site && address.width() > 120.0;
        let site = Point::new(address.x0 + 5.0 + STAR / 2.0, middle);
        let star = Point::new(address.x1 - 5.0 - STAR / 2.0, middle);
        let has_film = parts.has_film && address.width() > 160.0;
        let has_reader = parts.has_reader && address.width() > 140.0;
        let reader = Point::new(star.x - if has_star { STAR + 2.0 } else { 0.0 }, middle);
        let film = Point::new(reader.x - if has_reader { STAR + 2.0 } else { 0.0 }, middle);
        let has_map = parts.has_map && address.width() > 200.0;
        let map = Point::new(film.x - if has_film { STAR + 2.0 } else { 0.0 }, middle);

        let bar = Rect::new(0.0, height, width, height + BOOKMARKS_HEIGHT);
        let bookmark = |left: f64, width: f64| {
            Rect::new(
                left,
                height + 1.0,
                left + width,
                height + BOOKMARKS_HEIGHT - 3.0,
            )
        };
        let mut bookmarks = Vec::new();
        let mut more = None;
        let mut other = None;
        if let Some(view) = parts.bookmarks {
            let mut room = width - MARGIN;
            if let Some(view) = &view.other {
                room -= view.width;
                other = Some(bookmark(room, view.width));
            }
            let all: f64 = view.items.iter().map(|item| item.width).sum();
            let has_more = view.has_more || MARGIN + all > room;
            if has_more {
                room -= MORE;
            }
            let mut left = MARGIN;
            for item in &view.items {
                if left + item.width > room {
                    break;
                }
                bookmarks.push(bookmark(left, item.width));
                left += item.width;
            }
            more = has_more.then(|| bookmark(left, MORE));
        }
        let capture = parts.capture.map(|button| {
            let top = height + if parts.bookmarks.is_some() { BOOKMARKS_HEIGHT } else { 0.0 };
            let bar = Rect::new(0.0, top, width, top + capture_sign::HEIGHT);
            (bar, CaptureSign::stop_area(bar, button))
        });
        Self {
            bottom: height,
            capture,
            window_buttons,
            new_tab: has_tabs.then(|| button(after_tabs, TABS_HEIGHT / 2.0)),
            tabs,
            tabs_top: if frame.is_maximized { 0.0 } else { TAB_GAP },
            back: button(bar_left, middle),
            forward: button(bar_left + BUTTON, middle),
            reload: button(bar_left + 2.0 * BUTTON, middle),
            address,
            site: has_site.then(|| Rect::from_center_size(site, (STAR, STAR))),
            star: has_star.then(|| Rect::from_center_size(star, (STAR, STAR))),
            film: has_film.then(|| Rect::from_center_size(film, (STAR, STAR))),
            map: has_map.then(|| Rect::from_center_size(map, (STAR, STAR))),
            reader: has_reader.then(|| Rect::from_center_size(reader, (STAR, STAR))),
            update,
            focus,
            shield: button(shield_left, middle),
            downloads: has_downloads.then(|| button(downloads_left, middle)),
            extensions: (0..extensions)
                .map(|index| button(extensions_left + index as f64 * BUTTON, middle))
                .collect(),
            profile: has_profile.then(|| button(profile_left, middle)),
            menu: button(menu_left, middle),
            bar: parts.bookmarks.map(|_| bar),
            bookmarks,
            more,
            other,
        }
    }

    fn at(&self, point: Point) -> Option<Target> {
        // First, because in a narrow window they are over the rest.
        let targets = [Target::Minimize, Target::Maximize, Target::CloseWindow];
        let mut buttons = self.window_buttons.iter().flatten().zip(targets);
        if let Some((_, target)) = buttons.find(|(place, _)| place.contains(point)) {
            return Some(target);
        }
        let mut tabs = self.tabs.iter();
        let tab = tabs.find(|(_, tab)| Rect::new(tab.x0, self.tabs_top, tab.x1, tab.y1).contains(point));
        if let Some((index, tab)) = tab {
            return Some(match close_button(*tab) {
                Some(close) if close.contains(point) => Target::CloseTab(*index),
                _ => Target::Tab(*index),
            });
        }
        let one = |place: Option<Rect>, target| place.map(|place| (place, target));
        [
            (self.back, Target::Back),
            (self.forward, Target::Forward),
            (self.reload, Target::Reload),
        ]
        .into_iter()
        .chain(one(self.new_tab, Target::NewTab))
        .chain(one(self.site, Target::Site))
        .chain(one(self.star, Target::Star))
        .chain(one(self.film, Target::Film))
            .chain(one(self.map, Target::Map))
        .chain(one(self.reader, Target::Reader))
        .chain([
            (self.address, Target::Address),
            (self.shield, Target::Shield),
            (self.menu, Target::Menu),
        ])
        .chain(one(self.focus, Target::Focus))
        .chain(one(self.profile, Target::Profile))
        .chain(one(self.update, Target::Update))
        .chain(one(self.downloads, Target::Downloads))
        .chain(
            self.bookmarks
                .iter()
                .enumerate()
                .map(|(index, place)| (*place, Target::Bookmark(index))),
        )
        .chain(one(self.more, Target::MoreBookmarks))
        .chain(one(self.other, Target::OtherBookmarks))
        .chain(
            self.extensions
                .iter()
                .enumerate()
                .map(|(index, place)| (*place, Target::Extension(index))),
        )
        // Last, because the others are on it.
        .chain(one(self.bar, Target::BookmarksBar))
        .chain(one(self.capture.map(|(_, stop)| stop), Target::StopCapture))
        .chain(one(self.capture.map(|(sign, _)| sign), Target::Capture))
        .find(|(place, _)| place.contains(point))
        .map(|(_, target)| target)
    }

    fn area(&self, target: Target) -> Option<Rect> {
        let tab = |index| self.tabs.iter().find(|(tab, _)| *tab == index).map(|(_, place)| *place);
        match target {
            Target::Tab(index) => tab(index),
            Target::CloseTab(index) => tab(index).and_then(close_button),
            Target::NewTab => self.new_tab,
            Target::Back => Some(self.back),
            Target::Forward => Some(self.forward),
            Target::Reload => Some(self.reload),
            Target::Address => Some(self.address),
            Target::Shield => Some(self.shield),
            Target::Update => self.update,
            Target::Focus => self.focus,
            Target::Downloads => self.downloads,
            Target::Extension(index) => self.extensions.get(index).copied(),
            Target::Profile => self.profile,
            Target::Menu => Some(self.menu),
            Target::Capture => self.capture.map(|(sign, _)| sign),
            Target::StopCapture => self.capture.map(|(_, stop)| stop),
            Target::Site => self.site,
            Target::Star => self.star,
            Target::Film => self.film,
            Target::Map => self.map,
            Target::Reader => self.reader,
            Target::Bookmark(index) => self.bookmarks.get(index).copied(),
            Target::MoreBookmarks => self.more,
            Target::OtherBookmarks => self.other,
            Target::BookmarksBar => self.bar,
            Target::Minimize => self.window_buttons.map(|[place, _, _]| place),
            Target::Maximize => self.window_buttons.map(|[_, place, _]| place),
            Target::CloseWindow => self.window_buttons.map(|[_, _, place]| place),
            Target::SideToggle | Target::SideEdge | Target::Side => None,
        }
    }

    fn text_area(&self) -> Rect {
        let right = self
            .map
            .or(self.film)
            .or(self.reader)
            .or(self.star)
            .map_or(self.address.x1 - 12.0, |star| star.x0 - 4.0);
        let left = self.site.map_or(self.address.x0 + 12.0, |site| site.x1 + 4.0);
        Rect::new(
            left,
            self.address.y0,
            right,
            self.address.y1,
        )
    }

    /// Where a bookmark goes when it is let go at a point.
    fn drop(&self, view: &BookmarksView, point: Point) -> Option<DropPlace> {
        // It does not have to be exactly on the bar.
        if !self.bar?.inset((0.0, 8.0)).contains(point) {
            return None;
        }
        if self.other.is_some_and(|other| other.contains(point)) {
            return Some(DropPlace::IntoOther);
        }
        for (index, place) in self.bookmarks.iter().enumerate() {
            let part = (point.x - place.x0) / place.width();
            if part >= 1.0 {
                continue;
            }
            return Some(match view.items[index].is_folder {
                true if (0.25..0.75).contains(&part) => DropPlace::Into(index),
                _ if part < 0.5 => DropPlace::Before(index),
                _ => DropPlace::Before(index + 1),
            });
        }
        Some(DropPlace::Before(self.bookmarks.len()))
    }
}

/// The tabs that fit, with the active one among them.
fn shown_tabs(tabs: usize, active: usize, room: usize) -> Range<usize> {
    let room = room.max(1);
    let first = active
        .saturating_sub(room / 2)
        .min(tabs.saturating_sub(room));
    first..tabs.min(first + room)
}

/// Narrow tabs have none, so that they can still be clicked.
pub fn close_button(tab: Rect) -> Option<Rect> {
    (tab.width() > 80.0).then(|| {
        Rect::from_center_size((tab.x1 - 6.0 - CLOSE / 2.0, tab.center().y), (CLOSE, CLOSE))
    })
}

pub struct Strip {
    canvas: Canvas,
    address: Line,
    /// How far a long address has moved to the left, to keep the cursor in sight.
    address_offset: f64,
}

impl Strip {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window),
            address: Line::default(),
            address_offset: 0.0,
        }
    }

    pub fn show(&self) {
        self.canvas.show(0, 0);
    }

    /// See `Canvas::fill_window`.
    pub fn fill_window(&self, place: (i32, i32, i32, i32), color: Color) {
        self.canvas.fill_window(place, color);
    }

    /// The position in the address closest to a click, given the place of the click.
    pub fn address_position(&self, view: &View, x: f64) -> usize {
        let start = view.layout().text_area().x0 * view.scale - self.address_offset;
        let x = x * view.scale - start;
        self.address.position(x as f32, view.address.text().len())
    }

    pub fn draw(&mut self, fonts: &mut Fonts, view: &View) {
        let colors = colors(view.theme);
        let layout = view.layout();
        let scale = view.scale;
        let canvas = &mut self.canvas;
        let side = |length: f64| (length * scale).round() as u32;
        let bottom = layout.bar.map_or(layout.bottom, |bar| bar.y1);
        let bottom = layout.capture.map_or(bottom, |(sign, _)| sign.y1);
        canvas.begin(side(view.width), side(bottom));
        let whole = Rect::new(0.0, 0.0, view.width, bottom);
        canvas.fill(&scaled(whole, scale), colors.behind_tabs(view.frame.is_clear));
        let bar = scaled(
            Rect::new(0.0, layout.bottom - BAR_HEIGHT, view.width, bottom),
            scale,
        );
        let radius = if view.has_tabs { BAR_RADIUS * scale } else { 0.0 };
        canvas.fill(
            &RoundedRect::from_rect(bar, (radius, radius, 0.0, 0.0)),
            colors.front,
        );

        for (index, place) in &layout.tabs {
            let look = TabLook {
                is_active: *index == view.active,
                is_hovered: matches!(view.hovered,
                    Some(Target::Tab(hovered) | Target::CloseTab(hovered)) if hovered == *index),
                is_close_hovered: view.hovered == Some(Target::CloseTab(*index)),
                has_letter: false,
            };
            if let Some(color) = look.back(view.tabs[*index].color, colors) {
                canvas.fill(&rounded(*place, TAB_RADIUS, scale), color);
            }
            if let Some(color) = look.ring(view.tabs[*index].color, colors) {
                draw_ring(canvas, *place, TAB_RADIUS, scale, color);
            }
            draw_tab(
                canvas,
                fonts,
                colors,
                &view.tabs[*index],
                *place,
                look,
                scale,
            );
        }

        // Between tabs that have nothing behind them, for telling them apart.
        let is_plain = |index: usize| {
            index != view.active
                && view.tabs[index].color.is_none()
                && !matches!(view.hovered,
                    Some(Target::Tab(hovered) | Target::CloseTab(hovered)) if hovered == index)
        };
        for pair in layout.tabs.windows(2) {
            let [(one, place), (other, next)] = pair else {
                continue;
            };
            if is_plain(*one) && is_plain(*other) {
                let left = ((place.x1 + next.x0) / 2.0 * scale).floor();
                let (top, bottom) = (place.y0 + 7.0, place.y1 - 7.0);
                let width = scale.round().max(1.0);
                let line = Rect::new(left, top * scale, left + width, bottom * scale);
                canvas.fill(&line, colors.hover);
            }
        }

        let mut button = |place: Rect, target, icon: &[&[(f64, f64)]], is_on| {
            if view.hovered == Some(target) && is_on {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
            let color = if is_on { colors.text } else { colors.hover };
            draw_lines(canvas, place.center(), icon, scale, color);
        };
        if let Some(place) = layout.new_tab {
            button(place, Target::NewTab, PLUS, true);
        }
        button(layout.back, Target::Back, BACK, view.can_go_back);
        button(
            layout.forward,
            Target::Forward,
            FORWARD,
            view.can_go_forward,
        );
        let stops = (view.tabs.get(view.active)).is_some_and(|tab| tab.can_stop);
        let reload = if stops { STOP } else { RELOAD_ARROW };
        button(layout.reload, Target::Reload, reload, true);
        let mut arc = BezPath::new();
        let center = layout.reload.center();
        for step in 0..=24 {
            let angle = (-50.0 - f64::from(step) * 280.0 / 24.0).to_radians();
            let point = Point::new(
                (center.x + 5.5 * angle.cos()) * scale,
                (center.y + 5.5 * angle.sin()) * scale,
            );
            match step {
                0 => arc.move_to(point),
                _ => arc.line_to(point),
            }
        }
        if !stops {
            canvas.stroke(&arc, 1.5 * scale, colors.text);
        }

        if let (Some(place), Some(about)) = (layout.profile, view.profile) {
            if view.hovered == Some(Target::Profile) {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
            draw_avatar(canvas, fonts, about, None, place.center(), AVATAR, scale);
        }
        if view.hovered == Some(Target::Menu) {
            canvas.fill(&rounded(layout.menu, 6.0, scale), colors.hover);
        }
        draw_lines(canvas, layout.menu.center(), LINES, scale, colors.text);

        if view.hovered == Some(Target::Shield) {
            canvas.fill(&rounded(layout.shield, 6.0, scale), colors.hover);
        }
        draw_shield(canvas, fonts, colors, view.shield, layout.shield, scale);

        if let (Some(place), Some(update)) = (layout.update, view.update) {
            draw_update(canvas, fonts, view, colors, update, place);
        }
        if let (Some(place), Some(focus)) = (layout.focus, view.focus) {
            draw_focus(canvas, fonts, view, colors, focus, place);
        }

        if let (Some(place), Some(downloads)) = (layout.downloads, view.downloads) {
            if view.hovered == Some(Target::Downloads) {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
            let center = place.center() - Vec2::new(0.0, 1.0);
            draw_lines(canvas, center, SAVE, scale, colors.text);
            // Under the arrow: a line that fills up, or a whole one when there is nothing to wait
            // for or no telling how long it takes.
            let progress = downloads.progress.filter(|_| downloads.is_running);
            let line = Rect::new(
                center.x - 7.0,
                center.y + 6.5,
                center.x + 7.0,
                center.y + 8.5,
            );
            let whole = rounded(line, 1.0, scale);
            if downloads.is_running {
                canvas.fill(&whole, colors.faint.multiply_alpha(0.4));
                let end = line.x0 + line.width() * progress.unwrap_or(1.0).clamp(0.1, 1.0);
                let done = Rect::new(line.x0, line.y0, end, line.y1);
                canvas.fill(&rounded(done, 1.0, scale), colors.accent);
            } else {
                canvas.fill(&whole, colors.text);
            }
        }

        for (index, place) in layout.extensions.iter().enumerate() {
            if view.hovered == Some(Target::Extension(index)) {
                canvas.fill(&rounded(*place, 6.0, scale), colors.hover);
            }
            draw_extension(
                canvas,
                fonts,
                colors,
                &view.extensions[index],
                *place,
                scale,
            );
        }

        if let Some(bookmarks) = view.bookmarks {
            draw_bookmarks(canvas, fonts, view, bookmarks, colors, &layout);
        }

        if let (Some((bar, _)), Some(sign)) = (layout.capture, view.capture) {
            let is_hovered = view.hovered == Some(Target::StopCapture);
            sign.draw(canvas, view.theme, bar, is_hovered, scale);
        }

        // At the lower edge: how far the page has come.
        let progress = view.tabs.get(view.active).map_or(0.0, |tab| tab.progress);
        if progress > 0.0 {
            let line = Rect::new(0.0, bottom - 2.0, view.width * progress, bottom);
            canvas.fill(&scaled(line, scale), colors.accent);
        }

        if let Some(places) = layout.window_buttons {
            draw_window_buttons(canvas, view, colors, places);
        }

        self.draw_address(fonts, view, colors, &layout);
        self.canvas.finish();
    }

    fn draw_address(&mut self, fonts: &mut Fonts, view: &View, colors: &Colors, layout: &Layout) {
        let scale = view.scale;
        let canvas = &mut self.canvas;
        canvas.fill(&rounded(layout.address, 15.0, scale), colors.field);
        if view.is_address_focused {
            let border =
                RoundedRect::from_rect(scaled(layout.address.inset(-1.0), scale), 14.0 * scale);
            let path = vello_cpu::kurbo::Shape::to_path(&border, 0.1);
            canvas.stroke(&path, 2.0 * scale, colors.accent);
        }

        if let (Some(place), Some(site)) = (layout.site, view.site) {
            if view.hovered == Some(Target::Site) {
                canvas.fill(&rounded(place, STAR / 2.0, scale), colors.hover);
            }
            let color = if site.is_located { colors.accent } else { colors.faint };
            draw_sliders(canvas, place.center(), scale, color);
        }

        if let (Some(place), Some(is_bookmarked)) = (layout.star, view.is_bookmarked) {
            if view.hovered == Some(Target::Star) {
                canvas.fill(&rounded(place, STAR / 2.0, scale), colors.hover);
            }
            let star = star(place.center(), scale);
            if is_bookmarked {
                canvas.fill(&star, colors.accent);
                canvas.stroke(&star, 1.3 * scale, colors.accent);
            } else {
                canvas.stroke(&star, 1.3 * scale, colors.faint);
            }
        }

        if let (Some(place), Some(is_outside)) = (layout.film, view.film) {
            if view.hovered == Some(Target::Film) {
                canvas.fill(&rounded(place, STAR / 2.0, scale), colors.hover);
            }
            let color = if is_outside { colors.accent } else { colors.faint };
            let center = place.center();
            let screen = Rect::from_center_size(center, (15.0, 11.0));
            let border = RoundedRect::from_rect(scaled(screen, scale), 2.0 * scale);
            canvas.stroke(&vello_cpu::kurbo::Shape::to_path(&border, 0.1), 1.3 * scale, color);
            let film = Rect::new(center.x + 0.5, center.y, center.x + 5.5, center.y + 3.5);
            canvas.fill(&rounded(film, 0.5, scale), color);
        }

        if let Some(place) = layout.map {
            if view.hovered == Some(Target::Map) {
                canvas.fill(&rounded(place, STAR / 2.0, scale), colors.hover);
            }
            draw_walker(canvas, colors, place.center(), scale);
        }

        if let (Some(place), Some(is_reading)) = (layout.reader, view.reader) {
            if view.hovered == Some(Target::Reader) {
                canvas.fill(&rounded(place, STAR / 2.0, scale), colors.hover);
            }
            let color = if is_reading { colors.accent } else { colors.faint };
            draw_book(canvas, place.center(), scale, color);
        }

        let field = view.address;
        let composing = field.composing();
        let cursor = field.cursor() + composing.len();
        let mut text = field.text().to_owned();
        text.insert_str(field.cursor(), composing);
        let size = (TEXT_SIZE * scale) as f32;
        let hint = (text.is_empty()).then(|| {
            let hint = match crate::private::is_private() {
                true => "Search or type an address (private window)",
                false => "Search or type an address",
            };
            fonts.line(hint, size)
        });
        self.address = fonts.line(&text, size);

        let area = scaled(layout.text_area(), scale);
        let cursor_x = f64::from(self.address.x(cursor));
        let most = (f64::from(self.address.width) + 2.0 - area.width()).max(0.0);
        self.address_offset = if view.is_address_focused {
            // Not `clamp`, which panics where there is no room at all.
            self.address_offset
                .max(cursor_x + 2.0 - area.width())
                .min(cursor_x)
                .clamp(0.0, most)
        } else {
            0.0
        };

        canvas.clip(area.inset((2.0, 0.0)));
        let left = area.x0 - self.address_offset;
        let (top, bottom) = (area.y0 + 6.0 * scale, area.y1 - 6.0 * scale);
        let baseline = area.center().y + TEXT_SIZE * 0.36 * scale;
        let selection = field.selection();
        if view.is_address_focused && !selection.is_empty() && composing.is_empty() {
            let (start, end) = (
                f64::from(self.address.x(selection.start)),
                f64::from(self.address.x(selection.end)),
            );
            let place = Rect::new(left + start.min(end), top, left + start.max(end), bottom);
            canvas.fill(&place, colors.selection);
        }
        if let Some(hint) = hint {
            canvas.text(&hint, size, (left, baseline), colors.faint);
        }
        canvas.text(&self.address, size, (left, baseline), colors.text);
        if !composing.is_empty() {
            let start = left + f64::from(self.address.x(field.cursor()));
            let place = Rect::new(start, bottom - scale, left + cursor_x, bottom);
            canvas.fill(&place, colors.text);
        }
        if view.is_address_focused && selection.is_empty() {
            let x = (left + cursor_x).round();
            canvas.fill(
                &Rect::new(x, top, x + scale.round().max(1.0), bottom),
                colors.text,
            );
        }
        canvas.unclip();
    }
}

impl View<'_> {
    fn layout(&self) -> Layout {
        Layout::new(&Parts {
            width: self.width,
            frame: self.frame,
            tabs: self.has_tabs.then_some(self.tabs.len()),
            pinned: self.tabs.iter().take_while(|tab| tab.is_pinned).count(),
            active: self.in_sight,
            update: self.update,
            has_focus: self.focus.is_some(),
            has_downloads: self.downloads.is_some(),
            extensions: self.extensions.len(),
            has_profile: self.profile.is_some(),
            has_site: self.site.is_some(),
            has_star: self.is_bookmarked.is_some(),
            has_film: self.film.is_some(),
            has_map: self.has_map,
            has_reader: self.reader.is_some(),
            bookmarks: self.bookmarks,
            capture: self.capture.map(|sign| sign.button),
        })
    }

    pub fn at(&self, x: f64, y: f64) -> Option<Target> {
        self.layout().at(Point::new(x, y))
    }

    /// Where the button for the largest size is, if it is ours.
    pub fn maximize_area(&self) -> Option<Rect> {
        self.layout().window_buttons.map(|[_, place, _]| place)
    }

    /// Where something is, if it shows.
    pub fn area(&self, target: Target) -> Option<Rect> {
        self.layout().area(target)
    }

    /// The buttons of the bar with the address, from the left, without those that do nothing now.
    pub fn toolbar(&self) -> Vec<Target> {
        let layout = self.layout();
        let mut targets = vec![Target::Reload];
        targets.extend(self.site.and(layout.site).map(|_| Target::Site));
        targets.push(Target::Address);
        let others = [
            (self.can_go_forward, Target::Forward),
            (self.can_go_back, Target::Back),
        ];
        for (_, target) in others.into_iter().filter(|(is_usable, _)| *is_usable) {
            targets.insert(0, target);
        }
        let shown = |target| layout.area(target).map(|_| target);
        targets.extend([Target::Map, Target::Film, Target::Reader, Target::Star, Target::Focus, Target::Update, Target::Shield, Target::Downloads].into_iter().filter_map(shown));
        targets.extend((0..self.extensions.len()).map(Target::Extension));
        targets.extend(shown(Target::Profile));
        targets.push(Target::Menu);
        targets.extend([Target::Capture, Target::StopCapture].into_iter().filter_map(shown));
        targets
    }

    /// What can be chosen on the bar with the bookmarks, from the left.
    pub fn bookmark_targets(&self) -> Vec<Target> {
        let layout = self.layout();
        let mut targets: Vec<_> = (0..layout.bookmarks.len()).map(Target::Bookmark).collect();
        targets.extend(layout.more.map(|_| Target::MoreBookmarks));
        targets.extend(layout.other.map(|_| Target::OtherBookmarks));
        targets
    }

    /// The place in the row of tabs that is at `x`, or the closest one that shows.
    pub fn tab_place(&self, x: f64) -> usize {
        let tabs = self.layout().tabs;
        let under = tabs.iter().find(|(_, place)| x < place.x1 + 2.0);
        under.or(tabs.last()).map_or(0, |(index, _)| *index)
    }

    /// Where a tab is, if it shows.
    pub fn tab_area(&self, index: usize) -> Option<Rect> {
        let tabs = self.layout().tabs;
        let found = tabs.iter().find(|(tab, _)| *tab == index)?;
        Some(found.1)
    }

    /// Where the address bar is, for the window of an input method.
    pub fn address_area(&self) -> Rect {
        self.layout().address
    }

    pub fn star_area(&self) -> Option<Rect> {
        self.layout().star
    }

    /// Where a bookmark is, or one of the folders at the end of the bar.
    pub fn bookmark_area(&self, target: Target) -> Option<Rect> {
        let layout = self.layout();
        match target {
            Target::Bookmark(index) => layout.bookmarks.get(index).copied(),
            Target::MoreBookmarks => layout.more,
            Target::OtherBookmarks => layout.other,
            _ => None,
        }
    }

    /// How many bookmarks fit.
    pub fn shown_bookmarks(&self) -> usize {
        self.layout().bookmarks.len()
    }

    pub fn drop_at(&self, x: f64, y: f64) -> Option<DropPlace> {
        self.layout().drop(self.bookmarks?, Point::new(x, y))
    }

    /// None if the button does not show.
    pub fn update_area(&self) -> Option<Rect> {
        self.layout().update
    }

    /// None if the button does not show.
    pub fn focus_area(&self) -> Option<Rect> {
        self.layout().focus
    }

    pub fn shield_area(&self) -> Rect {
        self.layout().shield
    }

    pub fn menu_area(&self) -> Rect {
        self.layout().menu
    }

    /// The right edge of the button for downloads.
    pub fn downloads_right(&self) -> Option<f64> {
        self.layout().downloads.map(|place| place.x1)
    }

    /// The right edge of an extension's button.
    pub fn extension_right(&self, index: usize) -> Option<f64> {
        self.layout().extensions.get(index).map(|place| place.x1)
    }
}

/// How a tab is drawn, at the top or at the side.
#[derive(Clone, Copy)]
pub struct TabLook {
    pub is_active: bool,
    pub is_hovered: bool,
    pub is_close_hovered: bool,
    /// Whether a page without an icon gets the first letter of its title.
    pub has_letter: bool,
}

impl TabLook {
    /// The colour behind it.
    pub fn back(self, color: Option<TabColor>, colors: &Colors) -> Option<Color> {
        if let Some(color) = color {
            // The active one has to stand out among others with colours.
            let strength = match self {
                Self {
                    is_active: true, ..
                } => 1.0,
                Self {
                    is_hovered: true, ..
                } => 0.7,
                _ => 0.5,
            };
            return Some(color.of(colors.tabs).multiply_alpha(strength));
        }
        match self {
            Self {
                is_active: true, ..
            } => Some(colors.active.unwrap_or(colors.front)),
            Self {
                is_hovered: true, ..
            } => Some(colors.hover),
            _ => None,
        }
    }

    /// The line around the active tab if it has a colour of its own, which others can have too.
    pub fn ring(self, color: Option<TabColor>, colors: &Colors) -> Option<Color> {
        (self.is_active && color.is_some() && colors.active.is_some()).then_some(colors.text)
    }
}

/// Draws that line, inside of the tab's edge.
pub fn draw_ring(canvas: &mut Canvas, place: Rect, radius: f64, scale: f64, color: Color) {
    const WIDTH: f64 = 2.0;
    let line = rounded(place.inset(-WIDTH / 2.0), radius - WIDTH / 2.0, scale);
    canvas.stroke(&vello_cpu::kurbo::Shape::to_path(&line, 0.1), WIDTH * scale, color);
}

/// Draws what is on a tab.
pub fn draw_tab(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    colors: &Colors,
    tab: &TabView,
    place: Rect,
    look: TabLook,
    scale: f64,
) {
    let is_active = look.is_active;
    let is_colored = tab.color.is_some();
    // Signs in the accent colour would be lost on it.
    let active_back = colors.active.filter(|_| is_active && !is_colored);
    if let Some(group) = &tab.group {
        // Not at the edges, where the tab is round.
        let line = Rect::new(place.x0 + 8.0, place.y1 - 3.0, place.x1 - 8.0, place.y1 - 1.0);
        let color = group.color.map_or(colors.faint, |color| color.of(colors.tabs));
        let color = active_back.map_or(color, |_| mix(color, colors.text, 0.6));
        canvas.fill(&rounded(line, 1.0, scale), color);
    }
    let middle = place.center().y;
    // In the middle if there is only room for the icon.
    let icon_left = match (place.width() - ICON) / 2.0 {
        middle if tab.is_pinned && close_button(place).is_none() => place.x0 + middle,
        middle => place.x0 + middle.min(10.0),
    };
    let icon = Rect::from_center_size((icon_left + ICON / 2.0, middle), (ICON, ICON));
    let mut text_left = place.x0 + 12.0;
    if tab.is_loading {
        let dots = [-5.0, 0.0, 5.0].map(|x| (icon.center().x + x, middle));
        for dot in dots {
            let dot = Rect::from_center_size(dot, (3.0, 3.0));
            // The accent is too close to some of the colours.
            let color = if is_colored || active_back.is_some() { colors.text } else { colors.accent };
            canvas.fill(&rounded(dot, 1.5, scale), color);
        }
        text_left = icon.x1 + 8.0;
    } else if let Some(image) = &tab.icon {
        canvas.image(image, (icon.x0 * scale, icon.y0 * scale));
        text_left = icon.x1 + 8.0;
    } else if look.has_letter || tab.is_pinned {
        let letter = tab.title.chars().find(|letter| letter.is_alphanumeric());
        let letter: String = letter.into_iter().flat_map(char::to_uppercase).collect();
        canvas.fill(&rounded(icon.inset(1.0), 4.0, scale), colors.hover);
        let size = (10.0 * scale) as f32;
        let line = fonts.line(&letter, size);
        let left = icon.center().x * scale - f64::from(line.width) / 2.0;
        canvas.text(&line, size, (left, (middle + 3.6) * scale), colors.text);
        text_left = icon.x1 + 8.0;
    }

    if tab.has_news && !tab.is_loading {
        let dot = Point::new(icon.center().x, icon.y1 + 4.0);
        let dot = Rect::from_center_size(dot, (4.0, 4.0));
        let color = active_back.map_or(colors.accent, |_| colors.text);
        canvas.fill(&rounded(dot, 2.0, scale), color);
    }

    if tab.is_capturing || tab.is_captured {
        // Next to the title if there is no icon.
        let has_icon = text_left > icon.x1;
        let center = match has_icon {
            true => Point::new(icon.x1 - 1.0, icon.y0 + 1.0),
            false => Point::new(place.x0 + 15.0, middle),
        };
        let dot = |size| rounded(Rect::from_center_size(center, (size, size)), size / 2.0, scale);
        if has_icon || active_back.is_some() {
            // For telling it apart from any icon, and from what is behind the active tab.
            canvas.fill(&dot(12.0), colors.front);
        }
        if !has_icon {
            text_left = place.x0 + 25.0;
        }
        canvas.fill(&dot(8.0), dot_color(colors.text));
    }

    let close = close_button(place).filter(|_| !tab.is_pinned && (is_active || look.is_hovered));
    let text_right = close.map_or(place.x1 - 8.0, |close| close.x0 - 2.0);
    // Next to an icon in the middle there is only room for a piece of a letter.
    let has_text = !tab.is_pinned || close_button(place).is_some();
    if has_text && text_right > text_left {
        let size = (12.0 * scale) as f32;
        let line = fonts.line(&tab.title, size);
        let area = Rect::new(text_left, place.y0, text_right, place.y1);
        canvas.clip(scaled(area, scale));
        let color = if is_active || is_colored {
            colors.text
        } else {
            colors.faint
        };
        let baseline = (middle + 4.5) * scale;
        canvas.text(&line, size, (text_left * scale, baseline), color);
        canvas.unclip();
    }
    if let Some(close) = close {
        if look.is_close_hovered {
            canvas.fill(&rounded(close, 5.0, scale), colors.hover);
        }
        draw_lines(canvas, close.center(), CROSS, scale, colors.text);
    }
}

fn draw_bookmarks(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    view: &View,
    bookmarks: &BookmarksView,
    colors: &Colors,
    layout: &Layout,
) {
    let scale = view.scale;
    let size = (BOOKMARK_TEXT * scale) as f32;
    let baseline = layout.bottom + BOOKMARKS_HEIGHT / 2.0 - 1.0 + BOOKMARK_TEXT * 0.36;
    let shown = layout.bookmarks.iter().zip(&bookmarks.items).enumerate();
    let shown = shown.map(|(index, (place, item))| {
        let target = Target::Bookmark(index);
        (target, DropPlace::Into(index), *place, item)
    });
    let other = layout.other.zip(bookmarks.other.as_ref());
    let other =
        other.map(|(place, item)| (Target::OtherBookmarks, DropPlace::IntoOther, place, item));
    for (target, drop, place, item) in shown.chain(other) {
        if view.drop == Some(drop) {
            canvas.fill(&rounded(place, 6.0, scale), colors.selection);
        } else if view.hovered == Some(target) {
            canvas.fill(&rounded(place, 6.0, scale), colors.hover);
        }
        let left = place.x0 + BOOKMARK_PADDING;
        let icon = Point::new(left + ICON / 2.0, place.center().y);
        draw_icon(
            canvas,
            icon,
            item.icon.as_ref(),
            item.is_folder,
            scale,
            colors,
        );
        let text = left + ICON + ICON_GAP;
        if text < place.x1 {
            let area = Rect::new(text, place.y0, place.x1 - BOOKMARK_PADDING + 2.0, place.y1);
            canvas.clip(scaled(area, scale));
            canvas.text(
                &item.name,
                size,
                (text * scale, baseline * scale),
                colors.text,
            );
            canvas.unclip();
        }
    }
    if let Some(place) = layout.more {
        if view.hovered == Some(Target::MoreBookmarks) {
            canvas.fill(&rounded(place, 6.0, scale), colors.hover);
        }
        draw_lines(canvas, place.center(), CHEVRONS, scale, colors.text);
    }
    if let Some(DropPlace::Before(index)) = view.drop {
        let left = match layout.bookmarks.get(index) {
            Some(place) => place.x0,
            None => layout.bookmarks.last().map_or(MARGIN, |place| place.x1),
        };
        let line = Rect::new(
            left - 1.0,
            layout.bottom + 3.0,
            left + 1.0,
            layout.bottom + 25.0,
        );
        canvas.fill(&rounded(line, 1.0, scale), colors.accent);
    }
    if bookmarks.items.is_empty() && bookmarks.other.is_none() {
        let hint = match crate::private::is_private() {
            true => PRIVATE_HINT,
            false => HINT,
        };
        let hint = fonts.line(hint, size);
        let place = ((MARGIN + 4.0) * scale, baseline * scale);
        canvas.text(&hint, size, place, colors.faint);
    }
}

/// The icon of a page or a folder around a point.
pub fn draw_icon(
    canvas: &mut Canvas,
    center: Point,
    icon: Option<&Arc<Pixmap>>,
    is_folder: bool,
    scale: f64,
    colors: &Colors,
) {
    if let Some(icon) = icon {
        let corner = center - Vec2::new(ICON / 2.0, ICON / 2.0);
        canvas.image(icon, (corner.x * scale, corner.y * scale));
    } else {
        let lines = if is_folder { FOLDER } else { PAGE };
        draw_lines(canvas, center, lines, scale, colors.faint);
    }
}

/// A star around a point, which is in pixels of a screen without scaling.
pub fn star(center: Point, scale: f64) -> BezPath {
    let mut path = BezPath::new();
    for corner in 0..10 {
        let angle = (f64::from(corner) * 36.0 - 90.0).to_radians();
        let radius = if corner % 2 == 0 { 7.0 } else { 3.1 };
        let point = Point::new(
            (center.x + radius * angle.cos()) * scale,
            (center.y + 0.4 + radius * angle.sin()) * scale,
        );
        match corner {
            0 => path.move_to(point),
            _ => path.line_to(point),
        }
    }
    path.close_path();
    path
}

/// Draws a text box. `place` is with its border.
pub fn draw_field(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    field: &TextField,
    place: Rect,
    is_focused: bool,
    scale: f64,
    colors: &Colors,
) {
    let size = (TEXT_SIZE * scale) as f32;
    let field = &*field.shown();
    canvas.fill(&rounded(place, 6.0, scale), colors.field);
    let line = fonts.line(field.text(), size);
    let (area, left) = field_area(&line, field, place, is_focused, scale);
    canvas.clip(area.inset((2.0, 0.0)));
    let selection = field.selection();
    let (start, end) = (line.x(selection.start), line.x(selection.end));
    if is_focused && start != end {
        let (start, end) = (f64::from(start.min(end)), f64::from(start.max(end)));
        let selected = Rect::new(left + start, area.y0, left + end, area.y1);
        canvas.fill(&selected, colors.selection);
    }
    let baseline = area.center().y + TEXT_SIZE * 0.36 * scale;
    canvas.text(&line, size, (left, baseline), colors.text);
    if is_focused {
        let x = (left + f64::from(line.x(field.cursor()))).round();
        let cursor = Rect::new(x, area.y0, x + scale.round().max(1.0), area.y1);
        canvas.fill(&cursor, colors.text);
    }
    canvas.unclip();
}

/// The part of a text box with the text, and where the text starts, in pixels of the screen.
fn field_area(
    line: &Line,
    field: &TextField,
    place: Rect,
    is_focused: bool,
    scale: f64,
) -> (Rect, f64) {
    let area = scaled(place.inset((-8.0, -6.0)), scale);
    let cursor = f64::from(line.x(field.cursor()));
    let hidden = (cursor + 2.0 - area.width()).max(0.0);
    (area, area.x0 - if is_focused { hidden } else { 0.0 })
}

/// The position in the text of a text box that is closest to a click.
pub fn field_position(
    fonts: &mut Fonts,
    field: &TextField,
    place: Rect,
    is_focused: bool,
    scale: f64,
    x: f64,
) -> usize {
    let shown = field.shown();
    let line = fonts.line(shown.text(), (TEXT_SIZE * scale) as f32);
    let (_, left) = field_area(&line, &shown, place, is_focused, scale);
    field.position_of_shown(line.position((x * scale - left) as f32, shown.text().len()))
}

fn draw_extension(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    colors: &Colors,
    button: &ButtonView,
    place: Rect,
    scale: f64,
) {
    let center = place.center();
    if let Some(icon) = &button.icon {
        let corner = Rect::from_center_size(center, (ICON, ICON));
        canvas.image(icon, (corner.x0 * scale, corner.y0 * scale));
    } else {
        let shape = Rect::from_center_size(center, (18.0, 18.0));
        canvas.fill(&rounded(shape, 5.0, scale), colors.faint);
        let first: String = button.title.chars().take(1).collect();
        let size = (11.0 * scale) as f32;
        let letter = fonts.line(&first.to_uppercase(), size);
        let x = center.x * scale - f64::from(letter.width) / 2.0;
        canvas.text(&letter, size, (x, (center.y + 4.0) * scale), colors.front);
    }
    if !button.is_enabled {
        // Lets the button's surroundings through.
        let shape = Rect::from_center_size(center, (20.0, 20.0));
        canvas.fill(&scaled(shape, scale), colors.front.with_alpha(0.6));
    }

    let back = button.badge_color.unwrap_or(colors.accent);
    draw_badge(canvas, fonts, &button.badge, back, place, scale);
}

/// The buttons for the window, with thin lines as those of Windows.
fn draw_window_buttons(canvas: &mut Canvas, view: &View, colors: &Colors, places: [Rect; 3]) {
    let scale = view.scale;
    let targets = [Target::Minimize, Target::Maximize, Target::CloseWindow];
    let large = if view.frame.is_maximized { RESTORE } else { MAXIMIZE };
    let icons = [MINIMIZE, large, CLOSE_WINDOW];
    for ((place, target), icon) in places.into_iter().zip(targets).zip(icons) {
        let is_hovered = view.hovered == Some(target);
        let is_close = target == Target::CloseWindow;
        if is_hovered {
            let color = if is_close { CLOSE_RED } else { colors.hover };
            canvas.fill(&scaled(place, scale), color);
        }
        let color = match is_hovered {
            true if is_close => Color::WHITE,
            // As the system does for a window that the keys do not go to.
            false if !view.frame.is_focused => colors.faint,
            _ => colors.text,
        };
        // On whole pixels, so that the lines are sharp.
        let center = place.center();
        let width = scale.round().max(1.0);
        let shift = if width as u32 % 2 == 1 { 0.5 } else { 0.0 };
        let on_pixel = |at: f64| ((at * scale).floor() + shift) / scale;
        let center = Point::new(on_pixel(center.x), on_pixel(center.y));
        draw_lines_of(canvas, center, icon, scale, width, color);
    }
}

/// Two sliders, one pushed to the left and one to the right.
fn draw_sliders(canvas: &mut Canvas, center: Point, scale: f64, color: Color) {
    let knob = 2.1;
    for (y, x) in [(-3.2, -2.6), (3.2, 2.6)] {
        let ends: [&[(f64, f64)]; 2] = [&[(-6.0, y), (x - knob, y)], &[(x + knob, y), (6.0, y)]];
        draw_lines(canvas, center, &ends, scale, color);
        let middle = Point::new((center.x + x) * scale, (center.y + y) * scale);
        let circle = vello_cpu::kurbo::Circle::new(middle, knob * scale);
        let path = vello_cpu::kurbo::Shape::to_path(&circle, 0.1);
        canvas.stroke(&path, 1.4 * scale, color);
    }
}

/// Someone who walks.
fn draw_walker(canvas: &mut Canvas, colors: &Colors, center: Point, scale: f64) {
    let at = |x: f64, y: f64| Point::new((center.x + x) * scale, (center.y + y) * scale);
    canvas.fill(&vello_cpu::kurbo::Shape::to_path(&Circle::new(at(0.8, -6.2), 1.8 * scale), 0.1), colors.accent);
    let mut lines = BezPath::new();
    // From one foot over the hip to the other, the back, and the arms.
    for line in [
        &[(-3.4, 7.0), (-1.4, 3.4), (-0.2, 1.0), (2.2, 3.2), (3.0, 7.0)][..],
        &[(-0.2, 1.0), (0.4, -3.0)],
        &[(-3.2, 0.2), (-2.4, -2.0), (0.4, -3.0), (2.0, -0.8), (4.0, -0.2)],
    ] {
        lines.move_to(at(line[0].0, line[0].1));
        for (x, y) in &line[1..] {
            lines.line_to(at(*x, *y));
        }
    }
    canvas.stroke(&lines, 1.5 * scale, colors.accent);
}

/// An open book.
fn draw_book(canvas: &mut Canvas, center: Point, scale: f64, color: Color) {
    let point = |x: f64, y: f64| Point::new((center.x + x) * scale, (center.y + y) * scale);
    let mut book = BezPath::new();
    for side in [-1.0, 1.0] {
        book.move_to(point(0.0, -4.0));
        book.curve_to(point(side * 2.0, -5.6), point(side * 4.6, -5.8), point(side * 7.0, -5.2));
        book.line_to(point(side * 7.0, 4.4));
        book.curve_to(point(side * 4.6, 3.8), point(side * 2.0, 4.0), point(0.0, 5.6));
    }
    book.move_to(point(0.0, -4.0));
    book.line_to(point(0.0, 5.6));
    canvas.stroke(&book, 1.3 * scale, color);
}

/// A shield, with a line through it while the ad blocker is off.
fn draw_shield(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    colors: &Colors,
    shield: ShieldView,
    place: Rect,
    scale: f64,
) {
    let center = place.center();
    let point = |x: f64, y: f64| Point::new((center.x + x) * scale, (center.y + y) * scale);
    let mut path = BezPath::new();
    path.move_to(point(0.0, -7.0));
    path.quad_to(point(-2.5, -4.8), point(-6.0, -4.8));
    path.curve_to(point(-6.0, 1.5), point(-4.0, 5.0), point(0.0, 7.0));
    path.curve_to(point(4.0, 5.0), point(6.0, 1.5), point(6.0, -4.8));
    path.quad_to(point(2.5, -4.8), point(0.0, -7.0));
    path.close_path();
    if shield.is_on {
        canvas.stroke(&path, 1.5 * scale, colors.text);
    } else {
        canvas.stroke(&path, 1.5 * scale, colors.faint);
        draw_lines(canvas, center, STROKE, scale, colors.faint);
    }
    // Pop-ups are blocked also where ads are not.
    let count = shield.pop_ups + if shield.is_on { shield.blocked } else { 0 };
    if count > 0 {
        let count = match count {
            count @ ..1000 => count.to_string(),
            count => format!("{}k", count / 1000),
        };
        draw_badge(canvas, fonts, &count, colors.accent, place, scale);
    }
}

fn draw_update(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    view: &View,
    colors: &Colors,
    update: UpdateView,
    place: Rect,
) {
    let scale = view.scale;
    let shape = rounded(place, 12.0, scale);
    let (back, text) = match update {
        UpdateView::Ready => (colors.hover, colors.text),
        UpdateView::Urgent => (URGENT, Color::WHITE),
        UpdateView::Blocked => (colors.hover, colors.faint),
    };
    canvas.fill(&shape, back);
    if view.hovered == Some(Target::Update) {
        canvas.stroke(
            &vello_cpu::kurbo::Shape::to_path(&shape, 0.1),
            scale,
            colors.accent,
        );
    }
    let size = (BOOKMARK_TEXT * scale) as f32;
    let line = fonts.line(update.label().0, size);
    let x = place.center().x * scale - f64::from(line.width) / 2.0;
    let baseline = (place.center().y + BOOKMARK_TEXT * 0.36) * scale;
    canvas.text(&line, size, (x, baseline), text);
}

fn draw_focus(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    view: &View,
    colors: &Colors,
    focus: FocusView,
    place: Rect,
) {
    let scale = view.scale;
    let shape = rounded(place, 12.0, scale);
    let (back, text) = match focus.is_break {
        true => (colors.hover, colors.text),
        false => (FOCUS, Color::WHITE),
    };
    canvas.fill(&shape, back);
    if view.hovered == Some(Target::Focus) {
        let path = vello_cpu::kurbo::Shape::to_path(&shape, 0.1);
        canvas.stroke(&path, scale, colors.accent);
    }
    let size = (BOOKMARK_TEXT * scale) as f32;
    if place.width() < FocusView::WIDTH {
        return canvas.fill(&vello_cpu::kurbo::Circle::new((place.center().x * scale, place.center().y * scale), 4.0 * scale), text);
    }
    let line = fonts.line(&focus.label(), size);
    let x = place.center().x * scale - f64::from(line.width) / 2.0;
    let baseline = (place.center().y + BOOKMARK_TEXT * 0.36) * scale;
    canvas.text(&line, size, (x, baseline), text);
}

/// A few letters or digits over an icon.
fn draw_badge(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    text: &str,
    back: Color,
    place: Rect,
    scale: f64,
) {
    // Chromium has room for about four letters too.
    let text: String = text.chars().take(4).collect();
    if text.is_empty() {
        return;
    }
    let center = place.center();
    let size = (9.0 * scale) as f32;
    let line = fonts.line(&text, size);
    let width = (f64::from(line.width) / scale + 5.0).max(12.0);
    let right = (center.x + width / 2.0 + 4.0).min(place.x1);
    let shape = Rect::new(right - width, center.y + 1.0, right, center.y + 13.0);
    canvas.fill(&rounded(shape, 3.5, scale), back);
    let [red, green, blue, _] = back.components;
    let is_light = 0.3 * red + 0.59 * green + 0.11 * blue > 0.6;
    let color = Color::from_rgb8(0xff, 0xff, 0xff);
    let color = if is_light { Color::BLACK } else { color };
    let x = shape.center().x * scale - f64::from(line.width) / 2.0;
    canvas.text(&line, size, (x, (shape.y1 - 2.8) * scale), color);
}

/// What Windows has behind its button for closing.
const CLOSE_RED: Color = Color::from_rgb8(0xc4, 0x2b, 0x1c);

/// The sea of the start page. Dark enough for white letters.
const FOCUS: Color = Color::from_rgb8(0x1a, 0x64, 0x70);

/// Dark enough for white letters.
const URGENT: Color = Color::from_rgb8(0xb3, 0x3a, 0x1e);

const STROKE: &[&[(f64, f64)]] = &[&[(-7.0, 6.0), (7.0, -6.0)]];
pub const PLUS: &[&[(f64, f64)]] = &[&[(-5.0, 0.0), (5.0, 0.0)], &[(0.0, -5.0), (0.0, 5.0)]];
pub const CROSS: &[&[(f64, f64)]] = &[&[(-3.5, -3.5), (3.5, 3.5)], &[(-3.5, 3.5), (3.5, -3.5)]];
const STOP: &[&[(f64, f64)]] = &[&[(-4.5, -4.5), (4.5, 4.5)], &[(-4.5, 4.5), (4.5, -4.5)]];
const MINIMIZE: &[&[(f64, f64)]] = &[&[(-5.0, 0.0), (5.0, 0.0)]];
const MAXIMIZE: &[&[(f64, f64)]] = &[&[
    (-5.0, -5.0),
    (5.0, -5.0),
    (5.0, 5.0),
    (-5.0, 5.0),
    (-5.0, -5.0),
]];
const RESTORE: &[&[(f64, f64)]] = &[
    &[
        (-5.0, -3.0),
        (3.0, -3.0),
        (3.0, 5.0),
        (-5.0, 5.0),
        (-5.0, -3.0),
    ],
    &[(-3.0, -3.0), (-3.0, -5.0), (5.0, -5.0), (5.0, 3.0), (3.0, 3.0)],
];
const CLOSE_WINDOW: &[&[(f64, f64)]] =
    &[&[(-5.0, -5.0), (5.0, 5.0)], &[(-5.0, 5.0), (5.0, -5.0)]];
const CHEVRONS: &[&[(f64, f64)]] = &[
    &[(-5.0, -4.0), (-1.0, 0.0), (-5.0, 4.0)],
    &[(1.0, -4.0), (5.0, 0.0), (1.0, 4.0)],
];
const FOLDER: &[&[(f64, f64)]] = &[&[
    (-6.5, 5.0),
    (-6.5, -5.0),
    (-1.5, -5.0),
    (0.5, -3.0),
    (6.5, -3.0),
    (6.5, 5.0),
    (-6.5, 5.0),
]];
const PAGE: &[&[(f64, f64)]] = &[
    &[
        (-4.5, -6.0),
        (1.5, -6.0),
        (4.5, -3.0),
        (4.5, 6.0),
        (-4.5, 6.0),
        (-4.5, -6.0),
    ],
    &[(1.5, -6.0), (1.5, -3.0), (4.5, -3.0)],
];
const BACK: &[&[(f64, f64)]] = &[
    &[(5.5, 0.0), (-5.5, 0.0)],
    &[(-1.0, -4.5), (-5.5, 0.0), (-1.0, 4.5)],
];
const FORWARD: &[&[(f64, f64)]] = &[
    &[(-5.5, 0.0), (5.5, 0.0)],
    &[(1.0, -4.5), (5.5, 0.0), (1.0, 4.5)],
];
const SAVE: &[&[(f64, f64)]] = &[
    &[(0.0, -6.0), (0.0, 3.5)],
    &[(-4.0, -0.5), (0.0, 3.5), (4.0, -0.5)],
];
const LINES: &[&[(f64, f64)]] = &[
    &[(-6.0, -4.5), (6.0, -4.5)],
    &[(-6.0, 0.0), (6.0, 0.0)],
    &[(-6.0, 4.5), (6.0, 4.5)],
];
const RELOAD_ARROW: &[&[(f64, f64)]] = &[&[(4.8, -6.6), (4.4, -3.2), (1.0, -3.6)]];

pub fn draw_lines(
    canvas: &mut Canvas,
    center: Point,
    lines: &[&[(f64, f64)]],
    scale: f64,
    color: Color,
) {
    draw_lines_of(canvas, center, lines, scale, 1.5 * scale, color);
}

fn draw_lines_of(
    canvas: &mut Canvas,
    center: Point,
    lines: &[&[(f64, f64)]],
    scale: f64,
    width: f64,
    color: Color,
) {
    let mut path = BezPath::new();
    for line in lines {
        for (index, (x, y)) in line.iter().enumerate() {
            let point = Point::new((center.x + x) * scale, (center.y + y) * scale);
            match index {
                0 => path.move_to(point),
                _ => path.line_to(point),
            }
        }
    }
    canvas.stroke(&path, width, color);
}

pub fn mix(one: Color, other: Color, part: f32) -> Color {
    let mut mixed = one;
    for (component, other) in mixed.components.iter_mut().zip(other.components) {
        *component += (other - *component) * part;
    }
    mixed
}

pub fn scaled(place: Rect, scale: f64) -> Rect {
    place.scale_from_origin(scale)
}

pub fn rounded(place: Rect, radius: f64, scale: f64) -> RoundedRect {
    RoundedRect::from_rect(scaled(place, scale), radius * scale)
}

/// The circle of a profile, with its picture or its first letter.
pub fn draw_avatar(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    about: &About,
    // In place of its own picture, as large as that.
    instead: Option<Arc<Pixmap>>,
    center: Point,
    size: f64,
    scale: f64,
) {
    let [red, green, blue] = about.rgb();
    let center = Point::new(center.x * scale, center.y * scale);
    let circle = Circle::new(center, size / 2.0 * scale);
    canvas.fill(&circle, Color::from_rgb8(red, green, blue));
    let side = (size * scale).round();
    if let Some(image) = instead.or_else(|| about.image(side as u32)) {
        canvas.clip_to(&circle);
        canvas.image(&image, (center.x - side / 2.0, center.y - side / 2.0));
        return canvas.unclip();
    }
    if let Some(mut outline) = about.outline().and_then(|outline| BezPath::from_svg(outline).ok()) {
        // The pictures are on a square of 24.
        let zoom = size * 0.6 * scale / 24.0;
        let corner = center - Vec2::new(12.0 * zoom, 12.0 * zoom);
        outline.apply_affine(Affine::scale(zoom).then_translate(corner.to_vec2()));
        return canvas.fill(&outline, Color::WHITE);
    }
    let text_size = (size * 0.54 * scale) as f32;
    let letter = fonts.line(&about.letter(), text_size);
    let left = center.x - f64::from(letter.width) / 2.0;
    let baseline = center.y + f64::from(text_size) * 0.36;
    canvas.text(&letter, text_size, (left, baseline), Color::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mood::look::Description;

    #[test]
    fn every_scene_can_be_read() {
        let hues = (0..360).step_by(15).map(|hue| {
            let part = |shift: f32| (0.5 + 0.5 * (hue as f32 + shift).to_radians().cos()).clamp(0.0, 1.0);
            [part(0.0), part(-120.0), part(120.0)]
        });
        for [red, green, blue] in hues.chain([[0.0; 3], [1.0; 3], [0.5; 3]]) {
            for dim in [0.15, 0.5, 1.0] {
                let code = [red, green, blue].map(|part| (part * dim * 255.0) as u8);
                let code = format!("#{:02x}{:02x}{:02x}", code[0], code[1], code[2]);
                let text = format!("sky {code} to {code}\nsun .5 .5 {code}");
                for colors in tinted(&Description::read(&text).look) {
                    for back in [colors.back, colors.front, colors.field] {
                        assert!(contrast(colors.text, back) > 7.0, "text, {code}");
                        assert!(contrast(colors.faint, back) > 4.5, "faint text, {code}");
                    }
                    assert!(contrast(colors.accent, colors.front) > 4.5, "accent, {code}");
                    if let Some(active) = colors.active {
                        assert!(contrast(colors.text, active) > 4.5, "title of the active tab, {code}");
                        assert!(contrast(active, colors.back) > 2.5, "active tab, {code}");
                    }
                    assert!(contrast(colors.text, colors.selection) > 4.5, "selection, {code}");
                }
            }
        }
    }

    const ALL: [(&str, &Colors); 3] = [("light", &LIGHT), ("dark", &DARK), ("private", &PRIVATE)];

    #[test]
    fn texts_can_be_read() {
        for (name, colors) in ALL {
            // What is under the mouse gets a little lighter or darker.
            let hovered = |back| Color {
                components: [0, 1, 2, 3].map(|part| match part {
                    3 => 1.0,
                    part => mix(back, colors.hover, colors.hover.components[3]).components[part],
                }),
                ..back
            };
            for (what, text, back) in [
                ("text on the frame", colors.text, colors.back),
                ("text", colors.text, colors.front),
                ("text in a field", colors.text, colors.field),
                ("text under the mouse", colors.text, hovered(colors.front)),
                ("chosen text", colors.text, colors.selection),
                ("faint text on the frame", colors.faint, colors.back),
                ("faint text", colors.faint, colors.front),
                ("faint text in a field", colors.faint, colors.field),
                ("faint text on a card under the mouse", colors.faint, hovered(colors.field)),
                ("a sign or a word that stands out", colors.accent, colors.front),
                ("the same in a field", colors.accent, colors.field),
                ("the main button", colors.front, colors.accent),
            ] {
                let contrast = contrast(text, back);
                assert!(contrast >= 4.5, "{name}, {what}: {contrast}");
            }
        }
    }

    #[test]
    fn active_tab_stands_out() {
        let look = TabLook { is_active: true, is_hovered: false, is_close_hovered: false, has_letter: false };
        for (name, colors) in [("dark", &DARK), ("private", &PRIVATE)] {
            let back = look.back(None, colors).unwrap();
            let (title, frame) = (contrast(colors.text, back), contrast(back, colors.back));
            assert!(title >= 4.5, "{name}, title: {title}");
            assert!(frame >= 3.0, "{name}, frame: {frame}");
            // The sign that a page uses the camera has a ground of its own there.
            let sign = contrast(dot_color(colors.text), colors.front);
            assert!(sign >= 3.0, "{name}, sign of the camera: {sign}");
            assert!(look.ring(TabColor::after(None), colors).is_some(), "{name}");
        }
        assert_eq!(look.back(None, &LIGHT), Some(LIGHT.front));
    }

    #[test]
    fn focus_ring_can_be_seen() {
        for (name, colors) in ALL {
            for back in [colors.back, colors.front, colors.field] {
                let contrast = contrast(colors.accent, back);
                assert!(contrast >= 3.0, "{name}: {contrast}");
            }
        }
    }

    #[test]
    fn colored_tabs_can_be_read() {
        for (_, colors) in ALL {
            let mut color = None;
            while let Some(next) = TabColor::after(color) {
                color = Some(next);
                for (is_active, is_hovered) in [(true, false), (false, true), (false, false)] {
                    let look = TabLook {
                        is_active,
                        is_hovered,
                        is_close_hovered: false,
                        has_letter: false,
                    };
                    let back = look.back(color, colors).unwrap();
                    let back = mix(colors.back, back, back.components[3]);
                    let contrast = contrast(colors.text, back);
                    assert!(contrast >= 4.5, "{next:?}: {contrast}");
                }
            }
        }
    }

    #[test]
    fn everything_can_be_clicked() {
        for (width, has_focus) in [(500.0, false), (500.0, true), (1280.0, true), (3840.0, true)] {
            let mut fonts = Fonts::new();
            let mut bookmark =
                |name| BookmarkView::new(name, None, name == "folder", &mut fonts, 1.0);
            let bookmarks = BookmarksView {
                items: vec![bookmark("one"), bookmark("folder"), bookmark("")],
                has_more: true,
                other: Some(bookmark("other")),
            };
            let layout = Layout::new(&Parts {
                width,
                tabs: Some(5),
                active: 2,
                update: Some(UpdateView::Urgent),
                has_focus,
                has_downloads: true,
                extensions: 2,
                has_profile: true,
                has_site: true,
                has_star: true,
                has_film: true,
                has_map: true,
                has_reader: true,
                bookmarks: Some(&bookmarks),
                ..Parts::default()
            });
            let at = |place: Rect| layout.at(place.center()).unwrap();
            for (index, place) in &layout.tabs {
                assert_eq!(at(*place), Target::Tab(*index));
                if let Some(close) = close_button(*place) {
                    assert_eq!(at(close), Target::CloseTab(*index));
                }
            }
            assert_eq!(layout.tabs.len(), 5);
            // The keyboard finds everything where the mouse does.
            for target in [
                Target::Tab(1),
                Target::NewTab,
                Target::Back,
                Target::Forward,
                Target::Reload,
                Target::Address,
                Target::Shield,
                Target::Downloads,
                Target::Extension(1),
                Target::Menu,
                Target::Site,
                Target::Star,
                Target::Reader,
                Target::Bookmark(1),
                Target::MoreBookmarks,
                Target::OtherBookmarks,
            ] {
                assert_eq!(at(layout.area(target).unwrap()), target);
            }
            assert_eq!(layout.area(Target::Focus).map(at), has_focus.then_some(Target::Focus));
            // With everything else there too, a narrow window has no room for both.
            let has_film = width > 500.0 || !has_focus;
            assert_eq!(layout.area(Target::Film).map(at), has_film.then_some(Target::Film));
            assert!(layout.map.is_some() || width <= 500.0);
            if let Some(map) = layout.map {
                assert_eq!(at(map), Target::Map);
            }
            assert_eq!(layout.area(Target::Tab(5)), None);
            assert_eq!(at(layout.new_tab.unwrap()), Target::NewTab);
            assert_eq!(at(layout.back), Target::Back);
            assert_eq!(at(layout.forward), Target::Forward);
            assert_eq!(at(layout.reload), Target::Reload);
            assert_eq!(at(layout.address), Target::Address);
            assert_eq!(at(layout.shield), Target::Shield);
            assert_eq!(at(layout.menu), Target::Menu);
            assert_eq!(at(layout.profile.unwrap()), Target::Profile);
            assert_eq!(layout.update.is_some(), width > 500.0);
            if let Some(update) = layout.update {
                assert_eq!(at(update), Target::Update);
            }
            assert_eq!(at(layout.downloads.unwrap()), Target::Downloads);
            assert_eq!(at(layout.extensions[1]), Target::Extension(1));
            assert_eq!(at(layout.star.unwrap()), Target::Star);
            assert_eq!(layout.bookmarks.len(), 3);
            assert_eq!(at(layout.bookmarks[2]), Target::Bookmark(2));
            assert_eq!(at(layout.more.unwrap()), Target::MoreBookmarks);
            assert_eq!(at(layout.other.unwrap()), Target::OtherBookmarks);
            let below = Point::new(layout.more.unwrap().x1 + 1.0, layout.bottom + 5.0);
            assert_eq!(layout.at(below), Some(Target::BookmarksBar));
            assert_eq!(layout.at(Point::new(width - 1.0, 10.0)), None);

            let drop = |place: Rect, part: f64| {
                let x = place.x0 + place.width() * part;
                layout.drop(&bookmarks, Point::new(x, place.y0)).unwrap()
            };
            assert_eq!(drop(layout.bookmarks[0], 0.4), DropPlace::Before(0));
            assert_eq!(drop(layout.bookmarks[0], 0.6), DropPlace::Before(1));
            assert_eq!(drop(layout.bookmarks[1], 0.1), DropPlace::Before(1));
            assert_eq!(drop(layout.bookmarks[1], 0.5), DropPlace::Into(1));
            assert_eq!(drop(layout.more.unwrap(), 0.5), DropPlace::Before(3));
            assert_eq!(drop(layout.other.unwrap(), 0.5), DropPlace::IntoOther);
        }
    }

    #[test]
    fn tabs_at_the_side() {
        let layout = Layout::new(&Parts {
            width: 800.0,
            ..Parts::default()
        });
        assert_eq!(layout.bottom, BAR_HEIGHT);
        assert_eq!(layout.at(layout.back.center()), Some(Target::Back));
        assert!(layout.tabs.is_empty() && layout.new_tab.is_none());
    }

    #[test]
    fn frame_of_our_own() {
        let ours = FrameView {
            has_buttons: true,
            ..FrameView::default()
        };
        let mac = FrameView {
            left: 78.0,
            ..FrameView::default()
        };
        // The narrowest window there can be, and a large one.
        for width in [500.0, 1920.0] {
            for tabs in [None, Some(1), Some(60)] {
                let layout = |frame| {
                    Layout::new(&Parts {
                        width,
                        frame,
                        tabs,
                        extensions: 1,
                        ..Parts::default()
                    })
                };
                let own = layout(ours);
                let [small, large, close] = own.window_buttons.unwrap();
                assert_eq!(own.at(small.center()), Some(Target::Minimize));
                assert_eq!(own.at(large.center()), Some(Target::Maximize));
                assert_eq!(own.at(close.center()), Some(Target::CloseWindow));
                assert_eq!(own.at(Point::new(width - 0.5, 0.5)), Some(Target::CloseWindow));
                // Next to them there is always something to move the window with.
                let handle = |x: f64| Point::new(x, small.center().y);
                assert_eq!(own.at(handle(small.x0 - 2.0)), None);
                assert_eq!(own.at(handle(small.x0 - HANDLE + 2.0)), None);
                assert!(own.address.width() > 100.0);

                let mac = layout(mac);
                assert!(mac.window_buttons.is_none());
                assert_eq!(mac.at(Point::new(40.0, 20.0)), None);
                assert!(mac.address.width() > 100.0);
            }
        }
        let tabs = |is_maximized| {
            Layout::new(&Parts {
                width: 800.0,
                frame: FrameView {
                    is_maximized,
                    ..ours
                },
                tabs: Some(1),
                ..Parts::default()
            })
        };
        assert_eq!(tabs(true).at(Point::new(50.0, 0.0)), Some(Target::Tab(0)));
        assert_eq!(tabs(false).at(Point::new(50.0, 0.0)), None);
    }

    #[test]
    fn pinned_tabs() {
        for (width, pinned, tabs, active) in [
            (800.0, 3, 5, 0),
            (800.0, 3, 5, 4),
            (800.0, 2, 2, 1),
            (800.0, 3, 100, 60),
            (800.0, 60, 100, 40),
            (800.0, 60, 100, 99),
            (500.0, 60, 60, 59),
        ] {
            let layout = Layout::new(&Parts {
                width,
                tabs: Some(tabs),
                pinned,
                active,
                ..Parts::default()
            });
            assert!(layout.tabs.iter().any(|(index, _)| *index == active));
            assert!(layout.new_tab.unwrap().x1 <= width);
            for pair in layout.tabs.windows(2) {
                assert!(pair[0].0 < pair[1].0 && pair[0].1.x1 < pair[1].1.x0);
            }
            for (index, place) in &layout.tabs {
                assert_eq!(layout.at(place.center()), Some(Target::Tab(*index)));
                assert_eq!(place.width() == PINNED_TAB - 4.0, *index < pinned || tabs == 100);
            }
            assert_eq!(layout.tabs.iter().any(|(index, _)| *index >= pinned), tabs > pinned);
        }
    }

    #[test]
    fn many_tabs() {
        for active in [0, 50, 99] {
            let layout = Layout::new(&Parts {
                width: 800.0,
                tabs: Some(100),
                active,
                ..Parts::default()
            });
            assert!(layout.tabs.iter().any(|(index, _)| *index == active));
            assert!(layout.new_tab.unwrap().x1 <= 800.0);
        }
        assert_eq!(shown_tabs(3, 2, 10), 0..3);
        assert_eq!(shown_tabs(10, 9, 4), 6..10);
        // The smallest window there can be.
        Layout::new(&Parts {
            width: 1.0,
            tabs: Some(1),
            has_downloads: true,
            extensions: 3,
            has_star: true,
            bookmarks: Some(&BookmarksView::default()),
            ..Parts::default()
        });
    }
}
