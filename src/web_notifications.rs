//! Shows the notifications of websites: through the system, or over the window if the system has
//! nothing for that. What the user does with them goes back to the page or its service worker.
//!
//! Page processes are not to be trusted. So the permission is looked up here each time, the texts
//! and pictures have limits, and a page can only bring its tab to the front right after a click on
//! one of its notifications.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use image::imageops::{FilterType, resize};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use pixels::PixelFormat;
use sanderling::extensions::{Icon, Notification as Shown};
use sanderling_notifications::{App, Event, Notice, Notifier, Picture};
use servo::{
    EventLoopWaker, Notification, NotificationEvent, NotificationId, PermissionFeature, ServoDelegate,
    PushAct, PushAnswer, NotificationInfo, NotificationTextDirection, SharedRasterImage, WebViewId,
};
use servo_base::generic_channel::GenericCallback;
use servo_url::ImmutableOrigin;
use url::Url;

use crate::push::Push;
use crate::{permissions, private};

/// Whose notifications these are, among those of extensions, which have other ids.
pub const WEBSITE: &str = "website";

/// Of one site. The oldest makes room for a new one.
const MOST: usize = 20;
/// In characters.
const LONGEST_TITLE: usize = 200;
const LONGEST_TEXT: usize = 1000;
const LONGEST_BUTTON: usize = 60;
/// The longer side, in pixels. Systems show them no larger than that.
const LARGEST_ICON: u32 = 256;
const LARGEST_IMAGE: u32 = 1024;
/// A page that wants to show more has to do without the picture.
const MOST_PIXELS: u64 = 50_000_000;
/// How long after a click on a notification its page can come to the front.
const FOCUS_TIME: Duration = Duration::from_secs(5);
/// How long one over the window shows that does not ask to stay.
const LIFETIME: Duration = Duration::from_secs(8);

type Events = GenericCallback<NotificationEvent>;

/// One that the user can see, or that lies in the list of the system.
struct Entry {
    number: u64,
    id: NotificationId,
    origin: ImmutableOrigin,
    tag: String,
    /// None if it belongs to a service worker.
    page: Option<WebViewId>,
    events: Events,
    /// What a click opens, if no page or service worker hears of it.
    opens: Option<Url>,
    /// What the window needs to show it, and then whether it does, and until when.
    shown: Rc<Shown>,
    is_over_window: bool,
    stays: bool,
    until: Option<Instant>,
}

/// What a service worker has asked for.
pub struct Opening {
    pub url: Url,
    pub origin: ImmutableOrigin,
    pub answer: Option<GenericCallback<Option<WebViewId>>>,
}

pub struct WebNotifications {
    app: App,
    waker: Box<dyn EventLoopWaker>,
    notifier: OnceCell<Notifier>,
    sender: Sender<Event>,
    news: Receiver<Event>,
    /// The oldest first.
    entries: RefCell<Vec<Entry>>,
    last_number: Cell<u64>,
    /// Until when these pages may come to the front.
    may_focus: RefCell<HashMap<WebViewId, Instant>>,
    /// The pages that the user has just clicked on a notification of.
    clicked: RefCell<Vec<WebViewId>>,
    /// The tabs that are to come to the front.
    wanted: RefCell<Vec<WebViewId>>,
    openings: RefCell<Vec<Opening>>,
    /// How many the service workers of each site have shown.
    shown_by_workers: RefCell<HashMap<String, u64>>,
    /// Whether those over the window are others than before.
    has_changed: Cell<bool>,
    is_allowed: Box<dyn Fn(&ImmutableOrigin) -> bool>,
}

impl WebNotifications {
    /// `folder` is for pictures, which some systems only take as files.
    pub fn new(
        folder: PathBuf,
        waker: Box<dyn EventLoopWaker>,
        is_allowed: impl Fn(&ImmutableOrigin) -> bool + 'static,
    ) -> Self {
        let id = match cfg!(windows) {
            true => "Sanderling.Browser".to_owned(),
            false => sanderling::flatpak::id().unwrap_or_else(|| "sanderling".into()),
        };
        let (sender, news) = channel();
        Self {
            app: App { name: "Sanderling".into(), id, folder },
            waker,
            notifier: OnceCell::new(),
            sender,
            news,
            entries: RefCell::default(),
            last_number: Cell::default(),
            may_focus: RefCell::default(),
            clicked: RefCell::default(),
            wanted: RefCell::default(),
            openings: RefCell::default(),
            shown_by_workers: RefCell::default(),
            has_changed: Cell::default(),
            is_allowed: Box::new(is_allowed),
        }
    }

    fn notifier(&self) -> &Notifier {
        self.notifier.get_or_init(|| {
            let sender = self.sender.clone();
            let waker = std::sync::Mutex::new(self.waker.clone_box());
            Notifier::new(self.app.clone(), move |event| {
                let _ = sender.send(event);
                if let Ok(waker) = waker.lock() {
                    waker.wake();
                }
            })
        })
    }

    /// How many the service workers of this site have shown.
    pub fn shown_by_workers(&self, origin: &ImmutableOrigin) -> u64 {
        let site = origin.ascii_serialization();
        self.shown_by_workers.borrow().get(&*site).copied().unwrap_or_default()
    }

    /// Says that a site has done something without a page and without saying so itself.
    pub fn show_for_silent(&self, scope: &Url) {
        let Ok(events) = GenericCallback::new(|_| {}) else {
            return;
        };
        let origin = ImmutableOrigin::new(scope);
        let info = NotificationInfo {
            id: NotificationId::new(),
            title: name_of(&origin),
            body: "This site has been updated in the background.".into(),
            tag: "updated in the background".into(),
            language: "en".into(),
            direction: NotificationTextDirection::Auto,
            require_interaction: false,
            renotify: false,
            silent: Some(true),
            vibration: Vec::new(),
            timestamp: 0,
            icon_url: None,
            badge_url: None,
            image_url: None,
            actions: Vec::new(),
        };
        let id = info.id;
        self.show(None, Notification { info, origin, icon: None, image: None, events });
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            entry.opens = Some(scope.clone());
        }
    }

    pub fn show(&self, page: Option<WebViewId>, notification: Notification) {
        let Notification { info, origin, icon, image, events } = notification;
        if !(self.is_allowed)(&origin) {
            let _ = events.send(NotificationEvent::Refused);
            return;
        }
        if page.is_none() {
            let site = origin.ascii_serialization().into_owned();
            *self.shown_by_workers.borrow_mut().entry(site).or_default() += 1;
        }
        let mut entries = self.entries.borrow_mut();
        let is_old = |entry: &Entry| {
            entry.origin == origin && !info.tag.is_empty() && entry.tag == info.tag
        };
        let old = entries.iter().position(is_old).map(|index| entries.remove(index));
        // The system puts one with the same number in the place of the other.
        let number = match &old {
            Some(old) => old.number,
            None => {
                self.last_number.set(self.last_number.get() + 1);
                self.last_number.get()
            }
        };
        if let Some(old) = old {
            let _ = old.events.send(NotificationEvent::Closed { by_user: false });
            self.has_changed.set(self.has_changed.get() || old.is_over_window);
        }
        let own = entries.iter().filter(|entry| entry.origin == origin).count();
        if own >= MOST
            && let Some(oldest) = entries.iter().position(|entry| entry.origin == origin)
        {
            self.end(&entries.remove(oldest), false);
        }
        let source = name_of(&origin);
        let icon = icon.and_then(|icon| picture(&icon, LARGEST_ICON));
        let notice = Notice {
            id: number,
            title: shortened(&info.title, LONGEST_TITLE),
            body: shortened(&info.body, LONGEST_TEXT),
            source: source.clone(),
            image: image.and_then(|image| picture(&image, LARGEST_IMAGE)),
            buttons: (info.actions.iter().take(2))
                .map(|action| shortened(&action.title, LONGEST_BUTTON))
                .collect(),
            stays: info.require_interaction,
            is_silent: info.silent == Some(true),
            alerts_again: info.renotify,
            icon,
        };
        entries.push(Entry {
            number,
            id: info.id,
            origin,
            tag: info.tag,
            page,
            events: events.clone(),
            opens: None,
            shown: Rc::new(Shown {
                extension_id: WEBSITE.into(),
                id: number.to_string(),
                source,
                title: notice.title.clone(),
                message: notice.body.clone(),
                context: String::new(),
                icon: notice.icon.as_ref().and_then(to_icon),
                progress: None,
                buttons: notice.buttons.clone(),
            }),
            is_over_window: false,
            stays: notice.stays,
            until: None,
        });
        // The system keeps a list, which must not say what was going on in private windows.
        match private::is_private() {
            true => _ = self.sender.send(Event::Failed(number)),
            false => self.notifier().show(notice),
        }
        let _ = events.send(NotificationEvent::Shown);
    }

    /// Takes one away. `by_user` is whether the user has done that.
    fn end(&self, entry: &Entry, by_user: bool) {
        if entry.is_over_window {
            self.has_changed.set(true);
        } else {
            self.notifier().close(entry.number);
        }
        let _ = entry.events.send(NotificationEvent::Closed { by_user });
    }

    fn end_all(&self, is_over: impl Fn(&Entry) -> bool) {
        let over: Vec<_> = self.entries.borrow_mut().extract_if(.., |entry| is_over(entry)).collect();
        over.iter().for_each(|entry| self.end(entry, false));
    }

    /// The page or service worker does not want it any longer.
    pub fn close(&self, page: Option<WebViewId>, id: NotificationId) {
        self.end_all(|entry| entry.id == id && entry.page == page);
    }

    /// Another page has taken the place of this one, or it has closed.
    pub fn page_gone(&self, page: WebViewId) {
        self.may_focus.borrow_mut().remove(&page);
        self.end_all(|entry| entry.page == Some(page));
    }

    /// Call this when the user has taken back a permission.
    pub fn permissions_changed(&self) {
        self.end_all(|entry| !(self.is_allowed)(&entry.origin));
    }

    /// Whether a page may come to the front now, if it wants that.
    pub fn request_focus(&self, page: WebViewId, is_for_worker: bool) {
        let until = self.may_focus.borrow().get(&page).copied();
        if is_for_worker || until.is_some_and(|until| until > Instant::now()) {
            self.wanted.borrow_mut().push(page);
        }
    }

    /// The tabs that are to come to the front now.
    pub fn take_wanted(&self) -> Vec<WebViewId> {
        self.wanted.take()
    }

    /// The addresses that service workers want to open.
    pub fn take_openings(&self) -> Vec<Opening> {
        self.openings.take()
    }

    /// The pages that the user has just clicked on a notification of. They may open a window now.
    pub fn take_clicked(&self) -> Vec<WebViewId> {
        self.clicked.take()
    }

    /// Whether the windows have to show others than before.
    pub fn take_changed(&self) -> bool {
        self.has_changed.take()
    }

    /// Those that the system does not show.
    pub fn over_window(&self) -> Vec<Rc<Shown>> {
        let entries = self.entries.borrow();
        let shown = entries.iter().filter(|entry| entry.is_over_window);
        shown.map(|entry| entry.shown.clone()).collect()
    }

    /// The user has clicked on one over the window, or on a button of it.
    pub fn click_over_window(&self, id: &str, button: Option<usize>) {
        if let Ok(number) = id.parse() {
            self.clicked(number, button);
        }
    }

    pub fn close_over_window(&self, id: &str) {
        if let Ok(number) = id.parse() {
            self.closed(number, true);
        }
    }

    /// A click also takes it away, with the system as well as here.
    fn clicked(&self, number: u64, button: Option<usize>) {
        let mut entries = self.entries.borrow_mut();
        let Some(index) = entries.iter().position(|entry| entry.number == number) else {
            return;
        };
        let entry = entries.remove(index);
        if let Some(page) = entry.page {
            let until = Instant::now() + FOCUS_TIME;
            self.may_focus.borrow_mut().insert(page, until);
            self.clicked.borrow_mut().push(page);
        }
        if let Some(url) = entry.opens.clone() {
            let origin = entry.origin.clone();
            self.openings.borrow_mut().push(Opening { url, origin, answer: None });
        }
        let _ = entry.events.send(NotificationEvent::Clicked(button));
        self.end(&entry, false);
    }

    fn closed(&self, number: u64, by_user: bool) {
        let mut entries = self.entries.borrow_mut();
        if let Some(index) = entries.iter().position(|entry| entry.number == number) {
            let entry = entries.remove(index);
            self.has_changed.set(self.has_changed.get() || entry.is_over_window);
            let _ = entry.events.send(NotificationEvent::Closed { by_user });
        }
    }

    /// Takes in what the system says. `is_there` is whether a page is still in a tab. Returns when
    /// to call this again.
    pub fn tick(&self, is_there: impl Fn(WebViewId) -> bool) -> Option<Instant> {
        while let Ok(event) = self.news.try_recv() {
            match event {
                Event::Clicked(number, button) => self.clicked(number, button),
                Event::Closed { id, by_user: true } => self.closed(id, true),
                // It only lies in the list of the system now, where a click still counts.
                Event::Closed { by_user: false, .. } => {}
                Event::SwitchedOff(number) => self.closed(number, false),
                Event::Failed(number) => {
                    let mut entries = self.entries.borrow_mut();
                    let entry = entries.iter_mut().find(|entry| entry.number == number);
                    if let Some(entry) = entry {
                        entry.is_over_window = true;
                        entry.until = (!entry.stays).then(|| Instant::now() + LIFETIME);
                        self.has_changed.set(true);
                    }
                }
            }
        }
        if self.entries.borrow().is_empty() {
            return None;
        }
        let now = Instant::now();
        self.may_focus.borrow_mut().retain(|_, until| *until > now);
        self.end_all(|entry| {
            entry.until.is_some_and(|until| until <= now)
                || entry.page.is_some_and(|page| !is_there(page))
        });
        self.entries.borrow().iter().filter_map(|entry| entry.until).min()
    }

    /// Call this when the browser ends. Nobody could do anything for a click any longer.
    pub fn stop(&self) {
        self.entries.borrow_mut().clear();
        if let Some(notifier) = self.notifier.get() {
            notifier.close_all();
        }
    }
}

/// The notifications of service workers, and their push messages.
pub struct ForWorkers(pub Rc<WebNotifications>, pub Rc<Push>);

impl ServoDelegate for ForWorkers {
    fn site_permission(&self, origin: ImmutableOrigin, feature: PermissionFeature) -> Option<bool> {
        permissions::Workers.site_permission(origin, feature)
    }

    fn show_notification(&self, notification: Notification) {
        self.0.show(None, notification);
    }

    fn close_notification(&self, notification: NotificationId) {
        self.0.close(None, notification);
    }

    fn open_window_for_worker(
        &self,
        url: Url,
        origin: ImmutableOrigin,
        answer: GenericCallback<Option<WebViewId>>,
    ) {
        self.0.openings.borrow_mut().push(Opening { url, origin, answer: Some(answer) });
    }

    fn push(&self, scope: Url, act: PushAct, answer: Option<GenericCallback<PushAnswer>>) {
        let is_allowed = (self.0.is_allowed)(&ImmutableOrigin::new(&scope));
        self.1.ask(scope, act, answer, is_allowed);
    }
}

/// Without `https://`, as only such sites can have notifications, except on this computer.
fn name_of(origin: &ImmutableOrigin) -> String {
    let name = origin.ascii_serialization();
    name.strip_prefix("https://").unwrap_or(&name).to_owned()
}

/// Without characters that do something to the text around them.
fn shortened(text: &str, most: usize) -> String {
    let is_fine = |letter: &char| {
        *letter == '\n'
            || !letter.is_control() && !matches!(letter, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut letters = text.chars().filter(is_fine);
    let mut short: String = letters.by_ref().take(most).collect();
    if letters.next().is_some() {
        short.pop();
        short.push('…');
    }
    short
}

/// None if what the page's process says about it cannot be true.
fn picture(image: &SharedRasterImage, most: u32) -> Option<Picture> {
    let frame = image.frames.first()?;
    let (width, height) = (frame.width, frame.height);
    let count = u64::from(width) * u64::from(height);
    if count == 0 || count > MOST_PIXELS {
        return None;
    }
    let data = image.bytes.get(frame.byte_range.clone())?;
    let channels = match image.format {
        PixelFormat::K8 => 1,
        PixelFormat::KA8 => 2,
        PixelFormat::RGB8 => 3,
        PixelFormat::RGBA8 | PixelFormat::BGRA8 => 4,
    };
    let data = data.get(..count as usize * channels)?;
    let pixels = data.chunks_exact(channels).flat_map(|pixel| match image.format {
        PixelFormat::K8 => [pixel[0], pixel[0], pixel[0], 255],
        PixelFormat::KA8 => [pixel[0], pixel[0], pixel[0], pixel[1]],
        PixelFormat::RGB8 => [pixel[0], pixel[1], pixel[2], 255],
        PixelFormat::RGBA8 => [pixel[0], pixel[1], pixel[2], pixel[3]],
        PixelFormat::BGRA8 => [pixel[2], pixel[1], pixel[0], pixel[3]],
    });
    let whole = RgbaImage::from_raw(width, height, pixels.collect())?;
    let longer = width.max(height);
    let fitting = if longer > most {
        let side = |length: u32| {
            (u64::from(length) * u64::from(most) / u64::from(longer)).max(1) as u32
        };
        resize(&whole, side(width), side(height), FilterType::Triangle)
    } else {
        whole
    };
    Picture::new(fitting.width(), fitting.height(), fitting.into_raw())
}

/// As the window takes it.
fn to_icon(picture: &Picture) -> Option<Icon> {
    use base64::Engine;

    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&picture.pixels, picture.width, picture.height, ExtendedColorType::Rgba8)
        .ok()?;
    Some(Icon::Data(base64::prelude::BASE64_STANDARD.encode(png)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_cut_and_cannot_turn_others_around() {
        assert_eq!(shortened("short", 5), "short");
        assert_eq!(shortened("longer", 5), "long…");
        assert_eq!(shortened("a\u{202e}b\u{7}c\nd", 9), "abc\nd");
    }

    #[test]
    fn the_source_is_the_site() {
        let name = |url: &str| name_of(&ImmutableOrigin::new(&Url::parse(url).unwrap()));
        assert_eq!(name("https://mail.example/x?y"), "mail.example");
        assert_eq!(name("https://mail.example:8443/"), "mail.example:8443");
        assert_eq!(name("http://localhost:80/"), "http://localhost");
    }
}
