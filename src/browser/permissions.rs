//! Asks the user what a page may do, and shows and changes what each site may do. Devices are asked
//! about in `capture.rs`.

use sanderling::ad_block;
use sanderling_location::Problem;
use servo::{PermissionRequest, WebViewId};
use servo_url::ImmutableOrigin;
use url::Url;

use super::bookmark_bar::Choice as MenuChoice;
use super::capture::place_of;
use super::{Browser, locating};
use crate::capture::{is_own, site};
use crate::menu::Row;
use crate::overlay::Overlay;
use crate::permissions::{self, Kind, Stored};
use crate::private;
use crate::question::{Choice, Consent, Question};
use crate::settings::Settings;
use crate::strip::{self, SiteView};
use crate::tabs::Tabs;

/// What a page waits for.
pub struct Wish {
    pub page: WebViewId,
    /// Which of the pages that have been in the tab it is.
    pub number: u64,
    pub origin: ImmutableOrigin,
    pub kind: Kind,
    /// Dropping it is a no.
    pub request: PermissionRequest,
}

/// Which sites need no question. Private windows know nothing of what the others are allowed.
pub(super) fn choose(tabs: &Tabs, settings: &Settings) {
    let stored = settings.permissions();
    permissions::store(match private::is_private() {
        true => Stored::clone(&permissions::stored()).with_silence_of(stored),
        false => stored,
    });
    tabs.permissions_changed();
}

impl Browser {
    /// What the user has said for good about a site, for whoever asks without a page, such as
    /// notifications that come while none is open. None if there is nothing.
    #[allow(dead_code)]
    pub(super) fn site_permission(&self, kind: Kind, origin: &ImmutableOrigin) -> Option<bool> {
        permissions::stored().of_origin(origin, kind)
    }

    /// Keeps what a site may do, and lets it go on or stops it. None is that it has to ask.
    pub(super) fn set_permission(&mut self, site: &str, kind: Kind, choice: Option<bool>) {
        if private::is_private() {
            // Nothing of it is kept, but until the windows close it counts.
            let mut stored = Stored::clone(&permissions::stored());
            stored.set(site, kind, choice);
            permissions::store(stored);
            self.tabs.permissions_changed();
        } else {
            self.settings.set_permission(site, kind, choice);
            self.permissions_changed();
        }
        self.tabs.forget_answers(site, kind);
        self.redraw_strip();
    }

    pub(super) fn permissions_changed(&mut self) {
        choose(&self.tabs, &self.settings);
        self.save_settings();
    }

    /// Asks about the first wish of each page that the user has not answered yet.
    pub(super) fn update_permissions(&mut self) {
        let tabs = self.tabs.clone();
        let mut wishes = tabs.permission_wishes.take();
        // A question goes with its page.
        wishes.retain(|wish| {
            tabs.with_captures(wish.page, |captures, _| captures.page) == Some(wish.number)
        });
        // Something can have been decided in the meantime.
        let mut waiting = Vec::new();
        for wish in wishes {
            match tabs.may(wish.page, &wish.origin, wish.kind) {
                Some(true) => wish.request.allow(),
                Some(false) => wish.request.deny(),
                None => waiting.push(wish),
            }
        }
        let count = self.overlays.len();
        self.overlays.retain(|overlay| {
            overlay.permission().is_none_or(|kind| {
                waiting.iter().any(|wish| Some(wish.page) == overlay.page && wish.kind == kind)
            })
        });
        let mut is_changed = self.overlays.len() != count;
        let mut asked = Vec::new();
        for wish in &waiting {
            let is_asking = asked.contains(&wish.page)
                || (self.overlays.iter())
                    .any(|overlay| overlay.is_consent() && overlay.page == Some(wish.page));
            if !is_asking {
                asked.push(wish.page);
                self.ask_for(wish);
                is_changed = true;
            }
        }
        // None has come since, as pages are heard at another time.
        tabs.permission_wishes.replace(waiting);
        if is_changed {
            self.window.request_redraw();
        }
    }

    fn ask_for(&mut self, wish: &Wish) {
        let top = self.tabs.get(wish.page).and_then(|page| page.url());
        let is_own = is_own(top.as_ref(), &wish.origin);
        // A private window keeps it only as long as it is open.
        let can_keep = is_own
            && site(&wish.origin).is_some()
            && (wish.kind == Kind::Notifications || !private::is_private());
        let who = self.capture_site(&wish.origin);
        let top = top.filter(|_| !is_own).map(|top| self.capture_site(&ImmutableOrigin::new(&top)));
        let question = question(wish.kind, &place_of(&who, top.as_deref()), can_keep);
        self.leave_full_screen_for(wish.page);
        let (context, room) = (self.context.clone(), self.room());
        let overlay = Overlay::ask(Some(wish.page), question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
    }

    /// The user has answered the question on a page.
    pub(super) fn permission_answered(&mut self, page: WebViewId, kind: Kind, consent: Consent) {
        let wishes = self.tabs.permission_wishes.take();
        let Some(first) = wishes.iter().find(|wish| wish.page == page && wish.kind == kind) else {
            self.tabs.permission_wishes.replace(wishes);
            return;
        };
        let (number, origin) = (first.number, first.origin.clone());
        let is_kept = match (consent, site(&origin)) {
            (Consent::Always, Some(site)) => {
                self.set_permission(&site, kind, Some(true));
                true
            }
            (Consent::Block, Some(site)) => {
                self.set_permission(&site, kind, Some(false));
                true
            }
            _ => false,
        };
        self.tabs.with_captures(page, |captures, _| {
            if is_kept || captures.page != number {
                return;
            }
            let of_page = &mut captures.of_page;
            match consent {
                Consent::Now | Consent::Always => of_page.allow(&origin, kind),
                Consent::Never | Consent::Block => of_page.refuse(&origin, kind),
                Consent::Later => of_page.put_off(&origin, kind),
            }
        });
        let is_allowed = matches!(consent, Consent::Now | Consent::Always);
        let mut others = Vec::new();
        for wish in wishes {
            if wish.page != page || wish.kind != kind || wish.origin != origin {
                others.push(wish);
            } else if is_allowed {
                wish.request.allow();
            } else {
                wish.request.deny();
            }
        }
        self.tabs.permission_wishes.replace(others);
        self.redraw_strip();
        self.window.request_redraw();
    }

    /// What a page still waits for, which goes to another window with its tab.
    pub(super) fn wishes_leave(&mut self, page: WebViewId) -> Vec<Wish> {
        let all = self.tabs.permission_wishes.take();
        let (its, others) = all.into_iter().partition(|wish| wish.page == page);
        self.tabs.permission_wishes.replace(others);
        its
    }

    /// Pages cannot say why they do not know.
    pub(super) fn tell_of_no_location(&mut self, page: WebViewId, problem: &Problem) {
        let (title, text) = no_location(problem);
        let is_told = self.overlays.iter().any(|overlay| overlay.is_question() && overlay.page == Some(page));
        if is_told || !self.tabs.tell_once_of_location(page) {
            return;
        }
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

    // The button in the address bar

    /// None if the page is of no site that could have anything.
    pub(super) fn site_view(&self) -> Option<SiteView> {
        let page = self.tabs.page()?;
        self.page_site()?;
        Some(SiteView { is_located: locating::is_locating(page.id()) })
    }

    /// The origin of the page that shows, and what the settings call it.
    fn page_site(&self) -> Option<(Url, ImmutableOrigin, String)> {
        let url = self.tabs.url().filter(|url| matches!(url.scheme(), "http" | "https"))?;
        let origin = ImmutableOrigin::new(&url);
        let site = site(&origin)?;
        Some((url, origin, site))
    }

    pub(super) fn open_site_menu(&mut self) {
        self.close_popup();
        let Some((url, origin, site)) = self.page_site() else {
            return;
        };
        let is_secure = origin.is_potentially_trustworthy();
        let mut rows = vec![Row::new(&site, None)];
        rows.push(Row::new(
            match is_secure {
                true if url.scheme() == "https" => "The connection is encrypted",
                true => "This page comes from this computer",
                false => "The connection is not encrypted",
            },
            None,
        ));
        rows.push(Row::separator());
        for kind in Kind::ALL {
            let state = self.permission_state(&origin, &site, kind);
            let choice = is_secure.then_some(MenuChoice::SitePermission(kind));
            let row = Row::new(kind.name(), choice).with_value(state);
            rows.push(if is_secure { row.with_arrow() } else { row });
        }
        rows.push(Row::separator());
        // These are for all hosts of a domain, as in the menu of the shield.
        if let Some(domain) = ad_block::site(&url) {
            let settings = &self.settings;
            let is_on = |sites: &[String]| sites.contains(&domain);
            let (ads, pop_ups) = (is_on(&settings.ads_allowed_on), is_on(&settings.pop_ups_allowed_on));
            let network = is_on(&settings.local_network_allowed_on);
            if self.ad_blocker.is_on() {
                rows.push(Row::new("Show ads", MenuChoice::ToggleAdsOn(domain.clone())).with_check(ads));
            }
            if self.tabs.blocks_pop_ups.get() {
                let choice = MenuChoice::TogglePopUpsOn(domain.clone());
                rows.push(Row::new("Open pop-ups", choice).with_check(pop_ups));
            }
            let choice = MenuChoice::ToggleNetworkOn(domain);
            rows.push(Row::new("Reach devices in my network", choice).with_check(network));
            rows.push(Row::separator());
        }
        rows.push(Row::new("Cookies and site data…", MenuChoice::OpenSettings("privacy")));
        rows.push(Row::new("All site permissions…", MenuChoice::OpenSettings("sites")));
        let scale = self.window.scale_factor();
        let anchor = self.with_view(|view, _| view.area(strip::Target::Site));
        if let Some(anchor) = anchor {
            self.panel_from = Some(strip::Target::Site);
            self.open_menu(rows, strip::scaled(anchor, scale), false);
        }
    }

    fn permission_state(&self, origin: &ImmutableOrigin, site: &str, kind: Kind) -> &'static str {
        if let Some(choice) = permissions::stored().choice(site, kind) {
            return if choice { "Allowed" } else { "Blocked" };
        }
        let Some(page) = self.tabs.page() else {
            return "";
        };
        match self.tabs.may(page.id(), origin, kind) {
            Some(true) => "Allowed for now",
            Some(false) => "Blocked for now",
            None => "Ask",
        }
    }

    /// What the menu next to the one of the button has.
    pub(super) fn permission_rows(&self, kind: Kind) -> Vec<Row<MenuChoice>> {
        let Some((_, _, site)) = self.page_site() else {
            return Vec::new();
        };
        let now = permissions::stored().choice(&site, kind);
        [("Ask", None), ("Allow", Some(true)), ("Block", Some(false))]
            .map(|(label, choice)| {
                let wish = MenuChoice::SetPermission(site.clone(), kind, choice);
                Row::new(label, wish).with_check(choice == now)
            })
            .into()
    }

    pub(super) fn toggle_network_on(&mut self, site: String) {
        let sites = &mut self.settings.local_network_allowed_on;
        match sites.iter().position(|other| *other == site) {
            Some(index) => _ = sites.remove(index),
            None => sites.push(site),
        }
        self.network_choices_changed();
    }

    pub(super) fn network_choices_changed(&mut self) {
        let sites = &self.settings.local_network_allowed_on;
        self.extensions.allow_local_network_on(sites);
        self.save_settings();
    }
}

/// `who` is the site, and where it is if it is in another one.
fn question(kind: Kind, who: &str, can_keep: bool) -> Question {
    let permit = |consent| Choice::Permit(kind, consent);
    let (title, wish) = match kind {
        Kind::Location => ("Share your location?", "wants to know where you are"),
        Kind::Notifications => ("Show notifications?", "wants to show you notifications"),
        // These have questions of their own.
        Kind::Camera => ("Use your camera?", "wants to see you"),
        Kind::Microphone => ("Use your microphone?", "wants to hear you"),
    };
    let choices = match (kind, can_keep) {
        // Whoever wants them wants them later too.
        (Kind::Notifications, true) => vec![
            ("Allow", permit(Consent::Always)),
            ("Block", permit(Consent::Block)),
            ("Not now", permit(Consent::Later)),
        ],
        (_, true) => vec![
            ("Allow", permit(Consent::Now)),
            ("Always allow", permit(Consent::Always)),
            ("Don't allow", permit(Consent::Never)),
        ],
        (_, false) => vec![("Allow", permit(Consent::Now)), ("Don't allow", permit(Consent::Never))],
    };
    Question { title: title.into(), text: format!("{who} {wish}."), groups: Vec::new(), choices }
}

/// What to do if the system does not tell the browser where it is.
fn no_location(problem: &Problem) -> (&'static str, &'static str) {
    match problem {
        Problem::Denied => (
            "Location is turned off for Sanderling",
            if cfg!(windows) {
                "To use it, open the settings of Windows, go to Privacy & security, then Location, \
                 and turn on \"Location services\" and \"Let desktop apps access your location\"."
            } else if cfg!(target_os = "macos") {
                "To use it, open System Settings, go to Privacy & Security, then Location Services, \
                 and turn on Sanderling."
            } else {
                "To use it, turn on location services in the privacy settings of your system."
            },
        ),
        Problem::Failed(_) => (
            "Your location was not found",
            "Your system did not find out where this computer is. Check that location is turned on in \
             its settings.",
        ),
        Problem::Missing => (
            "This system does not know where it is",
            if cfg!(target_os = "linux") {
                "Websites can only get your location from the system. On Linux, that needs GeoClue, \
                 which is in the package \"geoclue-2.0\" or \"geoclue2\"."
            } else {
                "Websites can only get your location from the system, and it has no location service."
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions() {
        let last = |question: &Question| match question.choices.last().unwrap().1 {
            Choice::Permit(_, consent) => consent,
            _ => panic!("it is another question"),
        };
        let ask = question(Kind::Location, "map.test", true);
        assert_eq!(ask.text, "map.test wants to know where you are.");
        assert_eq!(ask.choices.len(), 3);
        // Escape is the last, and that has to be the careful one.
        assert_eq!(last(&ask), Consent::Never);
        let ask = question(Kind::Notifications, "chat.test", true);
        assert_eq!(last(&ask), Consent::Later);
        let ask = question(Kind::Notifications, "chat.test", false);
        assert_eq!(ask.choices.len(), 2);
    }
}
