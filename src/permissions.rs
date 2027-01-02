//! What each site may do: use the camera and the microphone, know where the user is, and show
//! notifications. The user says so once for the page that asks, or for good. The questions are in
//! `browser/permissions.rs` and, with the devices, in `browser/capture.rs`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use embedder_traits::capture::CaptureKind;
use serde::{Deserialize, Serialize};
use servo::{PermissionFeature, ServoDelegate};
use servo_url::ImmutableOrigin;
use url::Url;

use crate::capture::{is_own, site};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Camera,
    Microphone,
    Location,
    Notifications,
}

impl Kind {
    pub const ALL: [Self; 4] =
        [Self::Camera, Self::Microphone, Self::Location, Self::Notifications];

    pub fn name(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::Location => "Location",
            Self::Notifications => "Notifications",
        }
    }

    /// None for what the browser does not keep for each site.
    pub fn of(feature: PermissionFeature) -> Option<Self> {
        match feature {
            PermissionFeature::Camera => Some(Self::Camera),
            PermissionFeature::Microphone => Some(Self::Microphone),
            PermissionFeature::Geolocation => Some(Self::Location),
            PermissionFeature::Notifications => Some(Self::Notifications),
            _ => None,
        }
    }

    /// None for screens, which are asked about each time.
    pub fn of_device(kind: CaptureKind) -> Option<Self> {
        match kind {
            CaptureKind::Camera => Some(Self::Camera),
            // The names of speakers come with those of microphones.
            CaptureKind::Microphone | CaptureKind::Speaker => Some(Self::Microphone),
            CaptureKind::Screen => None,
        }
    }

    fn is_device(self) -> bool {
        matches!(self, Self::Camera | Self::Microphone)
    }
}

/// What the user has said for good.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    /// By the site, as [`site`] calls it.
    choices: HashMap<(String, Kind), bool>,
    /// What no site may ask for.
    silent: Vec<Kind>,
}

impl Stored {
    pub fn add(&mut self, sites: &[String], kind: Kind, is_allowed: bool) {
        for site in sites {
            // If the file has both, the careful one counts.
            let choice = self.choices.entry((site.clone(), kind)).or_insert(is_allowed);
            *choice &= is_allowed;
        }
    }

    pub fn silence(&mut self, kind: Kind) {
        self.silent.push(kind);
    }

    /// None is that it has to ask.
    pub fn set(&mut self, site: &str, kind: Kind, choice: Option<bool>) {
        let key = (site.to_owned(), kind);
        match choice {
            Some(is_allowed) => _ = self.choices.insert(key, is_allowed),
            None => _ = self.choices.remove(&key),
        }
    }

    /// For private windows, which know of no site what the others are allowed.
    pub fn with_silence_of(mut self, other: Self) -> Self {
        self.silent = other.silent;
        self
    }

    /// All of it, by the site and the kind, with whether it is allowed.
    pub fn by_site(&self) -> BTreeMap<&str, HashMap<Kind, bool>> {
        let mut sites = BTreeMap::<_, HashMap<_, _>>::new();
        for ((site, kind), is_allowed) in &self.choices {
            sites.entry(site.as_str()).or_default().insert(*kind, *is_allowed);
        }
        sites
    }

    /// None if the user has not decided.
    pub fn choice(&self, site: &str, kind: Kind) -> Option<bool> {
        self.choices.get(&(site.to_owned(), kind)).copied()
    }

    /// Whether anything of an origin may do something, whichever page it is in. None if the user has
    /// not decided. This is all that there is to say about a service worker, which has no tab.
    pub fn of_origin(&self, origin: &ImmutableOrigin, kind: Kind) -> Option<bool> {
        if !origin.is_potentially_trustworthy() {
            return Some(false);
        }
        let choice = site(origin).and_then(|site| self.choice(&site, kind));
        choice.or_else(|| self.silent.contains(&kind).then_some(false))
    }
}

thread_local! {
    /// All windows of the browser are on one thread and know the same.
    static STORED: RefCell<Rc<Stored>> = RefCell::default();
    static TAKEN_BACK: RefCell<Vec<(String, Kind)>> = const { RefCell::new(Vec::new()) };
}

pub fn stored() -> Rc<Stored> {
    STORED.with_borrow(Rc::clone)
}

pub fn store(stored: Stored) {
    let old = STORED.replace(Rc::new(stored));
    STORED.with_borrow(|new| {
        let gone = old.choices.iter().filter(|(_, is_allowed)| **is_allowed);
        let gone = gone.filter(|((site, kind), _)| new.choice(site, *kind) != Some(true));
        TAKEN_BACK.with_borrow_mut(|taken| taken.extend(gone.map(|(key, _)| key.clone())));
    });
}

/// The sites that were always allowed something and are not any more, since the last call for that
/// kind. What they have left behind, such as notifications, has to go.
pub fn taken_back(kind: Kind) -> Vec<String> {
    TAKEN_BACK.with_borrow_mut(|taken| {
        let (its, others) = std::mem::take(taken).into_iter().partition(|(_, of)| *of == kind);
        *taken = others;
        let its: Vec<(String, Kind)> = its;
        its.into_iter().map(|(site, _)| site).collect()
    })
}

/// Answers service workers, which ask without a tab.
pub struct Workers;

impl ServoDelegate for Workers {
    fn site_permission(&self, origin: ImmutableOrigin, feature: PermissionFeature) -> Option<bool> {
        stored().of_origin(&origin, Kind::of(feature)?)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Allowed,
    Refused,
    /// The user does not want to decide. The page is not told that it was refused.
    Later,
}

/// What the user has said to the page of a tab and the frames in it, until it goes. Another page
/// starts with a new one.
#[derive(Default)]
pub struct OfPage {
    answers: Vec<(ImmutableOrigin, Kind, Answer)>,
    /// Whether the user has stopped its camera and microphone. It then has to ask, whatever was
    /// allowed before.
    is_stopped: bool,
    /// Whether the user has read why it does not know where they are.
    pub is_told_of_location: bool,
}

impl OfPage {
    fn answer(&self, origin: &ImmutableOrigin, kind: Kind) -> Option<Answer> {
        let mut answers = self.answers.iter();
        let found = answers.find(|(other, of, _)| other == origin && *of == kind);
        found.map(|(.., answer)| *answer)
    }

    fn set(&mut self, origin: &ImmutableOrigin, kind: Kind, answer: Answer) {
        self.answers.retain(|(other, of, _)| !(other == origin && *of == kind));
        self.answers.push((origin.clone(), kind, answer));
    }

    /// Whether an origin may do something now. None if the user has to be asked.
    ///
    /// What the user always allows is only for the site itself: any other could have it in a frame
    /// that nobody sees. What is blocked is blocked everywhere.
    pub fn permission(
        &self,
        page: Option<&Url>,
        origin: &ImmutableOrigin,
        kind: Kind,
        stored: &Stored,
    ) -> Option<bool> {
        let is_own = is_own(page, origin);
        let of_origin = stored.of_origin(origin, kind);
        let is_blocked = of_origin == Some(false)
            && (site(origin).is_some_and(|site| stored.choice(&site, kind) == Some(false))
                || !origin.is_potentially_trustworthy());
        // Nobody could tell whose notifications they are, if a frame has them.
        if is_blocked || kind == Kind::Notifications && !is_own {
            return Some(false);
        }
        // It can have been allowed for good in another tab since the page was refused.
        if of_origin == Some(true) && is_own && !(self.is_stopped && kind.is_device()) {
            return Some(true);
        }
        match self.answer(origin, kind) {
            Some(Answer::Allowed) => Some(true),
            Some(Answer::Refused) => Some(false),
            Some(Answer::Later) | None => of_origin.filter(|is_allowed| !is_allowed),
        }
    }

    /// Whether it is only allowed until the page goes.
    pub fn is_for_now(&self, origin: &ImmutableOrigin, kind: Kind) -> bool {
        self.answer(origin, kind) == Some(Answer::Allowed)
    }

    pub fn allow(&mut self, origin: &ImmutableOrigin, kind: Kind) {
        self.set(origin, kind, Answer::Allowed);
    }

    /// Without another question until the page goes.
    pub fn refuse(&mut self, origin: &ImmutableOrigin, kind: Kind) {
        self.set(origin, kind, Answer::Refused);
    }

    /// No other question until the page goes, which does not hear a no.
    pub fn put_off(&mut self, origin: &ImmutableOrigin, kind: Kind) {
        self.set(origin, kind, Answer::Later);
    }

    pub fn is_put_off(&self, origin: &ImmutableOrigin, kind: Kind) -> bool {
        self.answer(origin, kind) == Some(Answer::Later)
    }

    /// The user has now said something for good, which takes the place of the rest.
    pub fn forget(&mut self, its_site: &str, kind: Kind) {
        self.answers.retain(|(origin, of, _)| {
            *of != kind || site(origin).is_none_or(|site| site != its_site)
        });
    }

    /// The camera and the microphone have to be asked about again.
    pub fn stop_devices(&mut self) {
        self.answers.retain(|(_, kind, answer)| !kind.is_device() || *answer != Answer::Allowed);
        self.is_stopped = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(address: &str) -> ImmutableOrigin {
        ImmutableOrigin::new(&Url::parse(address).unwrap())
    }

    fn known() -> Stored {
        let mut stored = Stored::default();
        stored.add(&["map.test".into()], Kind::Location, true);
        stored.add(&["evil.test".into()], Kind::Location, false);
        stored.add(&["map.test".into(), "both.test".into()], Kind::Notifications, true);
        stored.add(&["both.test".into()], Kind::Notifications, false);
        stored
    }

    #[test]
    fn what_is_kept_counts_for_the_site_itself() {
        let stored = known();
        let page = Url::parse("https://map.test/a").unwrap();
        let other = Url::parse("https://other.test/").unwrap();
        let (map, evil) = (origin("https://map.test/"), origin("https://evil.test/"));
        let may = |page, origin, kind| OfPage::default().permission(Some(page), origin, kind, &stored);
        assert_eq!(may(&page, &map, Kind::Location), Some(true));
        assert_eq!(may(&other, &map, Kind::Location), None, "in a frame");
        assert_eq!(may(&other, &evil, Kind::Location), Some(false), "in a frame");
        assert_eq!(may(&page, &map, Kind::Camera), None);
        assert_eq!(may(&page, &map, Kind::Notifications), Some(true));
        assert_eq!(may(&other, &map, Kind::Notifications), Some(false), "in a frame");
        let insecure = origin("http://map.test/");
        let its_page = Url::parse("http://map.test/").unwrap();
        assert_eq!(may(&its_page, &insecure, Kind::Location), Some(false));
        // Another port is another site.
        let port = Url::parse("https://map.test:8443/").unwrap();
        assert_eq!(may(&port, &origin(port.as_str()), Kind::Location), None);
    }

    #[test]
    fn answers_last_as_long_as_the_page() {
        let stored = known();
        let page = Url::parse("https://new.test/").unwrap();
        let new = origin("https://new.test/");
        let mut of_page = OfPage::default();
        of_page.allow(&new, Kind::Location);
        of_page.allow(&new, Kind::Camera);
        let may = |of_page: &OfPage, kind| of_page.permission(Some(&page), &new, kind, &stored);
        assert_eq!(may(&of_page, Kind::Location), Some(true));
        of_page.stop_devices();
        assert_eq!(may(&of_page, Kind::Location), Some(true));
        assert_eq!(may(&of_page, Kind::Camera), None);
        of_page.refuse(&new, Kind::Location);
        assert_eq!(may(&of_page, Kind::Location), Some(false));
        of_page.put_off(&new, Kind::Location);
        assert_eq!(may(&of_page, Kind::Location), None);
        assert!(of_page.is_put_off(&new, Kind::Location));
        of_page.forget("new.test", Kind::Location);
        assert!(!of_page.is_put_off(&new, Kind::Location));
    }

    #[test]
    fn a_block_is_stronger_than_an_answer() {
        let evil = origin("https://evil.test/");
        let page = Url::parse("https://evil.test/").unwrap();
        let mut of_page = OfPage::default();
        of_page.allow(&evil, Kind::Location);
        assert_eq!(of_page.permission(Some(&page), &evil, Kind::Location, &known()), Some(false));
    }

    #[test]
    fn nobody_asks_for_what_is_silent() {
        let mut stored = known();
        stored.silence(Kind::Location);
        let page = Url::parse("https://new.test/").unwrap();
        let new = origin("https://new.test/");
        let mut of_page = OfPage::default();
        assert_eq!(of_page.permission(Some(&page), &new, Kind::Location, &stored), Some(false));
        assert_eq!(of_page.permission(Some(&page), &new, Kind::Notifications, &stored), None);
        // Sites that the user has allowed still may.
        let map = Url::parse("https://map.test/").unwrap();
        let its = origin("https://map.test/");
        assert_eq!(of_page.permission(Some(&map), &its, Kind::Location, &stored), Some(true));
        of_page.allow(&new, Kind::Location);
        assert_eq!(of_page.permission(Some(&page), &new, Kind::Location, &stored), Some(true));
    }

    #[test]
    fn what_is_taken_back() {
        store(known());
        assert!(taken_back(Kind::Notifications).is_empty());
        let mut stored = known();
        stored.set("map.test", Kind::Notifications, None);
        stored.set("map.test", Kind::Location, Some(false));
        store(stored);
        assert_eq!(taken_back(Kind::Notifications), ["map.test"]);
        assert!(taken_back(Kind::Notifications).is_empty());
        assert_eq!(taken_back(Kind::Location), ["map.test"]);
    }

    #[test]
    fn service_workers() {
        let stored = known();
        let of = |address: &str| stored.of_origin(&origin(address), Kind::Notifications);
        assert_eq!(of("https://map.test/"), Some(true));
        assert_eq!(of("https://both.test/"), Some(false));
        assert_eq!(of("https://new.test/"), None);
        assert_eq!(of("http://map.test/"), Some(false));
    }
}
