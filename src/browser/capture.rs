//! Asks the user whether a page may use the camera, the microphone or the screen, and says as long
//! as one does.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use embedder_traits::capture::{CaptureError, CaptureKind, CaptureWish};
use sanderling::extensions::SCHEME;
use sanderling_capture::{Access, Device, Source};
use servo::{CaptureRequest, EventLoopWaker, WebViewId, WindowRenderingContext};
use servo_url::ImmutableOrigin;
use url::Url;

use super::Browser;
use crate::capture::{self, Asked, Plan, Wake};
use crate::capture_sign::{CaptureSign, SmallSign, User, shortened};
use crate::overlay::Overlay;
use crate::permissions::{self, Kind};
use crate::private;
use crate::question::{Choice, Consent, Group, Question};
use crate::screen_chooser::ScreenChooser;
use crate::tabs::TabId;

/// What another thread has found out, as the system can take its time. With the number of what was
/// asked for.
enum News {
    Devices(u64, Vec<Device>),
    /// None if the system does not let us see the screen.
    Sources(u64, Option<Vec<Source>>),
}

enum State {
    New,
    Looking,
    Asking(Asked),
    Choosing(Vec<Source>),
}

/// What a page waits for.
struct Pending {
    id: u64,
    page: WebViewId,
    /// Which of the pages that have been there it is. See `Captures::page`.
    number: u64,
    request: CaptureRequest,
    state: State,
}

pub(super) struct Capturing {
    sender: Sender<News>,
    news: Receiver<News>,
    /// Of one page, only the first is asked about.
    pending: Vec<Pending>,
    last_id: u64,
    /// Pages with a message that the system's settings are in the way.
    told: HashSet<WebViewId>,
    /// Who may know the addresses of this computer for calls, because of a camera or a microphone.
    in_calls: HashSet<(WebViewId, ImmutableOrigin)>,
    /// What the sign says, and at which scale it was made.
    shown: (Vec<User>, f64),
    pub(super) sign: Option<CaptureSign>,
    small_sign: SmallSign,
    first_tab: Option<TabId>,
}

impl Capturing {
    pub(super) fn new(window: Rc<WindowRenderingContext>) -> Self {
        let (sender, news) = channel();
        Self {
            sender,
            news,
            pending: Vec::new(),
            last_id: 0,
            told: HashSet::new(),
            in_calls: HashSet::new(),
            shown: (Vec::new(), 1.0),
            sign: None,
            small_sign: SmallSign::new(window),
            first_tab: None,
        }
    }

    fn take(&mut self, id: u64) -> Option<Pending> {
        let index = self.pending.iter().position(|pending| pending.id == id)?;
        Some(self.pending.remove(index))
    }

    /// Takes out what the question on a page is about.
    fn take_asked(&mut self, page: WebViewId) -> Option<Pending> {
        let is_it = |pending: &Pending| {
            pending.page == page && matches!(pending.state, State::Asking(_) | State::Choosing(_))
        };
        let index = self.pending.iter().position(is_it)?;
        Some(self.pending.remove(index))
    }

    /// For the page of a tab that goes to another window, where it is asked about anew.
    pub(super) fn take_requests_of(&mut self, page: WebViewId) -> Vec<(WebViewId, u64, CaptureRequest)> {
        let all = std::mem::take(&mut self.pending);
        let (its, others) = all.into_iter().partition(|pending| pending.page == page);
        self.pending = others;
        self.told.remove(&page);
        let its: Vec<Pending> = its;
        its.into_iter().map(|pending| (page, pending.number, pending.request)).collect()
    }
}

impl Browser {
    pub(super) fn update_captures(&mut self) {
        for (page, number, request) in self.tabs.capture_requests.take() {
            self.capturing.last_id += 1;
            let id = self.capturing.last_id;
            self.capturing.pending.push(Pending { id, page, number, request, state: State::New });
        }
        let tabs = self.tabs.clone();
        // A question goes with its page.
        self.capturing.pending.retain(|pending| {
            let number = tabs.with_captures(pending.page, |captures, _| captures.page);
            number == Some(pending.number)
        });
        while let Ok(news) = self.capturing.news.try_recv() {
            match news {
                News::Devices(id, devices) => self.found_devices(id, &devices),
                News::Sources(id, sources) => self.found_sources(id, sources),
            }
        }
        self.look_for_next();
        let pending = &self.capturing.pending;
        let count = self.overlays.len();
        self.overlays.retain(|overlay| {
            !overlay.asks_for_devices()
                || pending.iter().any(|pending| {
                    Some(pending.page) == overlay.page
                        && matches!(pending.state, State::Asking(_) | State::Choosing(_))
                })
        });
        if self.overlays.len() < count {
            self.window.request_redraw();
        }
        for (page, access) in self.tabs.clean_up_captures() {
            self.tell_of_system(page, access);
        }
        self.update_calls();
        self.update_capture_sign();
    }

    /// Before the page has its tracks, as its calls find their addresses right after that.
    fn update_calls(&mut self) {
        let now = self.tabs.heard_or_seen();
        for (page, origin) in self.capturing.in_calls.difference(&now) {
            self.servo.set_capturing(*page, origin, false);
        }
        for (page, origin) in now.difference(&self.capturing.in_calls) {
            self.servo.set_capturing(*page, origin, true);
        }
        self.capturing.in_calls = now;
    }

    /// Goes on with the first wish of each page.
    fn look_for_next(&mut self) {
        let mut pages = HashSet::new();
        let mut index = 0;
        while let Some(pending) = self.capturing.pending.get(index) {
            let is_first = pages.insert(pending.page);
            if !is_first || !matches!(pending.state, State::New) {
                index += 1;
                continue;
            }
            let (id, page) = (pending.id, pending.page);
            let origin = &pending.request.origin;
            let is_refused = kinds(&pending.request.wish)
                .iter()
                .any(|kind| self.capture_permission(page, origin, *kind) == Some(false));
            if is_refused {
                // Dropping it refuses it.
                self.capturing.pending.remove(index);
                pages.remove(&page);
                continue;
            }
            let is_screen = matches!(pending.request.wish, CaptureWish::Screen(_));
            self.capturing.pending[index].state = State::Looking;
            self.find_devices(id, is_screen);
            index += 1;
        }
    }

    fn capture_permission(
        &self,
        page: WebViewId,
        origin: &ImmutableOrigin,
        kind: CaptureKind,
    ) -> Option<bool> {
        let stored = permissions::stored();
        let permission = self.tabs.with_captures(page, |captures, url| {
            captures.permission(url.as_ref(), origin, kind, &stored)
        });
        permission.unwrap_or(Some(false))
    }

    fn find_devices(&self, id: u64, is_screen: bool) {
        let sender = self.capturing.sender.clone();
        let waker = self.waker.clone_box();
        thread::spawn(move || {
            let news = if is_screen {
                let sources = capture::may_use(Access::Screen).then(|| sanderling_capture::sources(true));
                // An error is as good as no screen at all.
                News::Sources(id, sources.map(Result::unwrap_or_default))
            } else {
                News::Devices(id, sanderling_capture::devices())
            };
            let _ = sender.send(news);
            waker.wake();
        });
    }

    fn found_devices(&mut self, id: u64, devices: &[Device]) {
        let Some(mut pending) = self.capturing.take(id) else {
            return;
        };
        let asked = match Asked::new(&pending.request, devices) {
            Ok(asked) => asked,
            Err(error) => {
                pending.request.answer(Err(error));
                return;
            }
        };
        let missing = self.missing(&pending, &asked);
        if missing.is_empty() {
            let plans = asked.plans(&pending.request, &[]);
            return self.start_capture(pending, plans);
        }
        let origin = &pending.request.origin;
        let groups = (asked.groups.iter())
            .filter(|(kind, _)| missing.contains(kind))
            .map(|(kind, devices)| Group {
                is_camera: *kind == CaptureKind::Camera,
                names: devices.iter().map(|device| device.label.clone()).collect(),
            })
            .collect();
        let top = self.tabs.get(pending.page).and_then(|page| page.url());
        let is_own = capture::is_own(top.as_ref(), origin);
        // Another site could have it in a frame that nobody sees.
        let can_always = is_own && capture::site(origin).is_some() && !private::is_private();
        let who = self.capture_site(origin);
        let top = top.filter(|_| !is_own).map(|top| self.capture_site(&ImmutableOrigin::new(&top)));
        let question = question(&who, top.as_deref(), &missing, groups, can_always);
        self.leave_full_screen_for(pending.page);
        let room = self.room();
        let overlay = Overlay::ask(
            Some(pending.page),
            question,
            self.context.clone(),
            &mut self.fonts,
            room,
        );
        self.overlays.push(overlay);
        pending.state = State::Asking(asked);
        // It is still the first of its page.
        self.capturing.pending.insert(0, pending);
        self.window.request_redraw();
    }

    /// What the user has to be asked about.
    fn missing(&self, pending: &Pending, asked: &Asked) -> Vec<CaptureKind> {
        let origin = &pending.request.origin;
        let is_missing =
            |kind: &CaptureKind| self.capture_permission(pending.page, origin, *kind) != Some(true);
        asked.kinds().filter(is_missing).collect()
    }

    fn found_sources(&mut self, id: u64, sources: Option<Vec<Source>>) {
        let Some(mut pending) = self.capturing.take(id) else {
            return;
        };
        let CaptureWish::Screen(wish) = &pending.request.wish else {
            return;
        };
        let Some(sources) = sources else {
            pending.request.answer(Err(CaptureError::NotAllowed));
            return self.tell_of_system(pending.page, Access::Screen);
        };
        if let Err(error) = capture::check_video(wish) {
            pending.request.answer(Err(error));
            return;
        }
        let Some(first) = sources.first() else {
            pending.request.answer(Err(CaptureError::NotFound));
            return;
        };
        let origin = &pending.request.origin;
        let is_allowed = self.capture_permission(pending.page, origin, CaptureKind::Screen);
        // Some systems have a window of their own for choosing.
        let chosen = sources.iter().find(|source| source.system_asks);
        if let Some(source) = chosen.or(is_allowed.eq(&Some(true)).then_some(first)) {
            let plan = Plan::Screen(source.id.clone(), wish.clone());
            return self.start_capture(pending, vec![plan]);
        }
        let who = self.capture_site(origin);
        self.leave_full_screen_for(pending.page);
        let room = self.room();
        let chooser = ScreenChooser::new(&who, &sources, &mut self.fonts, room);
        let context = self.context.clone();
        self.overlays.push(Overlay::choose_screen(pending.page, chooser, context, room));
        pending.state = State::Choosing(sources);
        self.capturing.pending.insert(0, pending);
        self.window.request_redraw();
    }

    /// The user has answered the question on a page.
    pub(super) fn capture_answered(&mut self, page: WebViewId, consent: Consent, chosen: &[usize]) {
        let Some(mut pending) = self.capturing.take_asked(page) else {
            return;
        };
        let State::Asking(asked) = std::mem::replace(&mut pending.state, State::Looking) else {
            return;
        };
        let is_allowed = matches!(consent, Consent::Now | Consent::Always);
        let missing = self.missing(&pending, &asked);
        let origin = pending.request.origin.clone();
        let is_known = self.tabs.with_captures(page, |captures, _| {
            if captures.page != pending.number {
                return false;
            }
            for kind in &missing {
                captures.answer(&origin, *kind, is_allowed);
            }
            true
        });
        if is_known != Some(true) || !is_allowed {
            return self.window.request_redraw();
        }
        if consent == Consent::Always
            && let Some(site) = capture::site(&origin)
        {
            for kind in missing.iter().filter_map(|kind| Kind::of_device(*kind)) {
                self.settings.set_permission(&site, kind, Some(true));
            }
            self.permissions_changed();
        }
        // The question had only those that were missing.
        let mut chosen = chosen.iter();
        let chosen: Vec<_> = (asked.kinds())
            .map(|kind| match missing.contains(&kind) {
                true => chosen.next().copied().unwrap_or(0),
                false => 0,
            })
            .collect();
        let plans = asked.plans(&pending.request, &chosen);
        self.start_capture(pending, plans);
    }

    /// The user has chosen a screen or a window for a page, or none.
    pub(super) fn screen_chosen(&mut self, page: WebViewId, chosen: Option<usize>) {
        let Some(pending) = self.capturing.take_asked(page) else {
            return;
        };
        let (State::Choosing(sources), CaptureWish::Screen(wish)) =
            (&pending.state, &pending.request.wish)
        else {
            return;
        };
        if let Some(source) = chosen.and_then(|chosen| sources.get(chosen)) {
            let plan = Plan::Screen(source.id.clone(), wish.clone());
            self.start_capture(pending, vec![plan]);
        }
    }

    fn start_capture(&mut self, pending: Pending, plans: Vec<Plan>) {
        let waker = self.waker.clone();
        let wake: Wake = Arc::new(move || waker.wake());
        let stored = permissions::stored();
        self.tabs.with_captures(pending.page, |captures, url| {
            if captures.page == pending.number {
                captures.start(url.as_ref(), pending.request, plans, &stored, wake);
            }
        });
        self.update_calls();
    }

    /// The user has to see what a question is about.
    pub(super) fn leave_full_screen_for(&self, page: WebViewId) {
        if let Some(shown) = self.tabs.page().filter(|shown| shown.id() == page)
            && self.tabs.is_fullscreen.get()
        {
            shown.exit_fullscreen();
        }
    }

    /// Pages cannot say why there is no picture.
    fn tell_of_system(&mut self, page: WebViewId, access: Access) {
        self.capturing.told.retain(|page| {
            self.overlays.iter().any(|overlay| overlay.is_question() && overlay.page == Some(*page))
        });
        if !self.tabs.has(page) || !self.capturing.told.insert(page) {
            return;
        }
        let (title, text) = system_refusal(access);
        let question = Question {
            title: title.into(),
            text: text.into(),
            groups: Vec::new(),
            choices: vec![("OK", Choice::Close)],
        };
        let (context, room) = (self.context.clone(), self.room());
        let overlay = Overlay::ask(Some(page), question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
        self.window.request_redraw();
    }

    /// What a site is called in questions and on the sign.
    pub(super) fn capture_site(&self, origin: &ImmutableOrigin) -> String {
        if let ImmutableOrigin::Tuple(scheme, host, _) = origin
            && scheme == SCHEME
            && let Some((name, _)) = self.extensions.name_and_icon(&host.to_string())
        {
            return extension_name(&name);
        }
        let site = capture::site(origin).unwrap_or_else(|| "This file".into());
        shortened(site.strip_prefix("http://").unwrap_or(&site))
    }

    fn update_capture_sign(&mut self) {
        let capturing = self.tabs.capturing();
        let mut users: Vec<User> = Vec::new();
        for (_, origin, kind) in &capturing {
            let name = self.capture_site(origin);
            let index = users.iter().position(|user| user.name == name).unwrap_or_else(|| {
                users.push(User { name, ..User::default() });
                users.len() - 1
            });
            match kind {
                CaptureKind::Camera => users[index].camera = true,
                CaptureKind::Microphone | CaptureKind::Speaker => users[index].microphone = true,
                CaptureKind::Screen => users[index].screen = true,
            }
        }
        for name in self.extensions.controllers(|page| self.tabs.has(page)) {
            let name = extension_name(&name);
            match users.iter_mut().find(|user| user.name == name) {
                Some(user) => user.control = true,
                None => users.push(User { name, control: true, ..User::default() }),
            }
        }
        // The tab that shows, or else the first.
        let shown = self.tabs.id_at(self.tabs.active_index());
        let mut tabs = capturing.iter().map(|(tab, ..)| *tab);
        self.capturing.first_tab = (tabs.clone().find(|tab| Some(*tab) == shown)).or(tabs.next());
        let now = (users, self.window.scale_factor());
        if now == self.capturing.shown {
            return;
        }
        let (users, scale) = &now;
        self.capturing.sign =
            (!users.is_empty()).then(|| CaptureSign::new(users, &mut self.fonts, *scale));
        self.capturing.shown = now;
        let shows = self.capturing.sign.is_some();
        if self.tabs.shows_capture.replace(shows) != shows {
            self.arrange_side();
            self.page_area_changed();
        }
        self.redraw_strip();
    }

    pub(super) fn draw_small_capture_sign(&mut self) {
        let users = &self.capturing.shown.0;
        if self.tabs.is_fullscreen.get() && !users.is_empty() {
            let room = Browser::room(self);
            self.capturing.small_sign.draw(&self.capturing.shown.0, room);
        }
    }

    /// What a page still waits for, which goes to another window with its tab.
    pub(super) fn captures_leave(&mut self, page: WebViewId) -> Vec<(WebViewId, u64, CaptureRequest)> {
        let mut requests = self.capturing.take_requests_of(page);
        let new = self.tabs.capture_requests.take();
        let (its, others) = new.into_iter().partition(|(other, ..)| *other == page);
        self.tabs.capture_requests.replace(others);
        requests.extend::<Vec<_>>(its);
        requests
    }

    /// The user has clicked the sign.
    pub(super) fn show_capturing_tab(&self) {
        if let Some(index) = self.capturing.first_tab.and_then(|tab| self.tabs.index_of(tab)) {
            self.tabs.activate(index);
        }
    }
}

fn extension_name(name: &str) -> String {
    let name: String = name.chars().take(40).collect();
    format!("The extension “{name}”")
}

fn kinds(wish: &CaptureWish) -> Vec<CaptureKind> {
    match wish {
        CaptureWish::Screen(_) => vec![CaptureKind::Screen],
        CaptureWish::Devices { audio, video } => {
            let camera = video.as_ref().map(|_| CaptureKind::Camera);
            let microphone = audio.as_ref().map(|_| CaptureKind::Microphone);
            camera.into_iter().chain(microphone).collect()
        }
    }
}

/// `top` is the page if `who` is only in a frame of it.
pub(super) fn place_of(who: &str, top: Option<&str>) -> String {
    match top {
        Some(top) => format!("{who}, which is inside {top},"),
        None => who.to_owned(),
    }
}

fn question(
    who: &str,
    top: Option<&str>,
    kinds: &[CaptureKind],
    groups: Vec<Group>,
    can_always: bool,
) -> Question {
    let has = |kind| kinds.contains(&kind);
    let (devices, wants) = match (has(CaptureKind::Camera), has(CaptureKind::Microphone)) {
        (true, true) => ("camera and microphone", "see and hear you"),
        (true, false) => ("camera", "see you"),
        _ => ("microphone", "hear you"),
    };
    let who = place_of(who, top);
    let mut choices = vec![("Allow", Choice::Consent(Consent::Now))];
    if can_always {
        choices.push(("Always allow", Choice::Consent(Consent::Always)));
    }
    choices.push(("Don't allow", Choice::Consent(Consent::Never)));
    Question {
        title: format!("Use your {devices}?"),
        text: format!("{who} wants to {wants}."),
        groups,
        choices,
    }
}

/// What to do if the system does not let the browser have something.
fn system_refusal(access: Access) -> (&'static str, &'static str) {
    let title = match access {
        Access::Camera => "The camera is turned off for Sanderling",
        Access::Microphone => "The microphone is turned off for Sanderling",
        Access::Screen => "Sanderling may not see the screen",
    };
    let text = match access {
        Access::Camera if cfg!(windows) => {
            "To use it, open the settings of Windows, go to Privacy & security, then Camera, and turn \
             on \"Let desktop apps access your camera\"."
        }
        Access::Microphone if cfg!(windows) => {
            "To use it, open the settings of Windows, go to Privacy & security, then Microphone, and \
             turn on \"Let desktop apps access your microphone\"."
        }
        Access::Camera if cfg!(target_os = "macos") => {
            "To use it, open System Settings, go to Privacy & Security, then Camera, and turn on \
             Sanderling."
        }
        Access::Microphone if cfg!(target_os = "macos") => {
            "To use it, open System Settings, go to Privacy & Security, then Microphone, and turn on \
             Sanderling."
        }
        Access::Screen if cfg!(target_os = "macos") => {
            "To share it, open System Settings, go to Privacy & Security, then Screen & System Audio \
             Recording, and turn on Sanderling. Then start Sanderling again."
        }
        Access::Camera => {
            "The system does not let your user open it. On many systems, users of cameras have to be \
             in the group \"video\"."
        }
        Access::Microphone => "The system does not let your user open it. Look at its sound settings.",
        Access::Screen => "The system does not allow it. Look at its privacy settings.",
    };
    (title, text)
}

/// What the settings call the site of an address that the user has typed.
pub(super) fn site_for_settings(url: &Url) -> Option<String> {
    let origin = ImmutableOrigin::new(url);
    (origin.is_potentially_trustworthy()).then(|| capture::site(&origin)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_say_who_wants_what() {
        let (camera, microphone) = (CaptureKind::Camera, CaptureKind::Microphone);
        let ask = question("meet.test", None, &[camera, microphone], Vec::new(), true);
        assert_eq!(ask.title, "Use your camera and microphone?");
        assert_eq!(ask.text, "meet.test wants to see and hear you.");
        assert_eq!(ask.choices.len(), 3);
        let ask = question("meet.test", Some("other.test"), &[microphone], Vec::new(), false);
        assert_eq!(ask.title, "Use your microphone?");
        assert!(ask.text.contains("meet.test") && ask.text.contains("inside other.test"));
        // Escape is the last, and that has to be the careful one.
        let last = &ask.choices[ask.choices.len() - 1].1;
        assert!(ask.choices.len() == 2 && matches!(last, Choice::Consent(Consent::Never)));
    }

    #[test]
    fn typed_addresses_become_sites() {
        let site = |address: &str| site_for_settings(&Url::parse(address).unwrap());
        assert_eq!(site("https://www.meet.test/room").as_deref(), Some("www.meet.test"));
        assert_eq!(site("http://localhost:3000/").as_deref(), Some("http://localhost:3000"));
        // It would never be used.
        assert_eq!(site("http://meet.test/"), None);
    }
}
