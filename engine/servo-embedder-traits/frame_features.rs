/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: which pages in frames may use cameras, microphones, screens, the location,
//! the full screen and `fetchLater`, and keep the screen on. This is the part of
//! <https://w3c.github.io/webappsec-permissions-policy/> that is about these. All but the last are
//! for the site of the tab alone, unless the pages around a frame say otherwise.

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_url::ImmutableOrigin;
use url::{Host, Url};

/// More than this, in one list, is no list that a person has written.
const MOST_ORIGINS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameFeature {
    Camera,
    Microphone,
    DisplayCapture,
    Geolocation,
    Fullscreen,
    /// <https://fetch.spec.whatwg.org/#dom-permissionspolicy-deferred-fetch>
    DeferredFetch,
    /// <https://fetch.spec.whatwg.org/#dom-permissionspolicy-deferred-fetch-minimal>
    DeferredFetchMinimal,
    ScreenWakeLock,
    /// `XMLHttpRequest` that stops the page until the answer is there.
    SyncXhr,
}

/// How many [`FrameFeature`]s there are.
const COUNT: usize = FrameFeature::ALL.len();

impl FrameFeature {
    const ALL: [Self; 9] = [
        Self::Camera,
        Self::Microphone,
        Self::DisplayCapture,
        Self::Geolocation,
        Self::Fullscreen,
        Self::DeferredFetch,
        Self::DeferredFetchMinimal,
        Self::ScreenWakeLock,
        Self::SyncXhr,
    ];

    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "camera" => Self::Camera,
            "microphone" => Self::Microphone,
            "display-capture" => Self::DisplayCapture,
            "geolocation" => Self::Geolocation,
            "fullscreen" => Self::Fullscreen,
            "deferred-fetch" => Self::DeferredFetch,
            "deferred-fetch-minimal" => Self::DeferredFetchMinimal,
            "screen-wake-lock" => Self::ScreenWakeLock,
            "sync-xhr" => Self::SyncXhr,
            _ => return None,
        })
    }

    /// Who may use it in a frame that says nothing about it, in a page of this origin.
    /// <https://w3c.github.io/webappsec-permissions-policy/#default-allowlist>
    fn default_allowlist(self, origin: &ImmutableOrigin) -> Allowlist {
        match self {
            Self::DeferredFetchMinimal | Self::SyncXhr => Allowlist::all(),
            _ => Allowlist::only(origin),
        }
    }
}

/// Origins that may use something.
#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct Allowlist {
    is_for_all: bool,
    /// For any page without an origin, as in a sandboxed frame that is allowed for itself.
    is_for_opaque: bool,
    origins: Vec<ImmutableOrigin>,
    /// Those of all hosts below another one, as in `https://*.example.com`.
    #[ignore_malloc_size_of = "Few"]
    below: Vec<(String, String, u16)>,
}

impl Allowlist {
    pub fn all() -> Self {
        Self { is_for_all: true, ..Default::default() }
    }

    fn only(origin: &ImmutableOrigin) -> Self {
        Self { origins: vec![origin.clone()], ..Default::default() }
    }

    fn matches(&self, origin: &ImmutableOrigin) -> bool {
        let is_below = |(scheme, parent, port): &(String, String, u16)| match origin {
            ImmutableOrigin::Tuple(its_scheme, Host::Domain(host), its_port) => {
                its_scheme == scheme &&
                    its_port == port &&
                    host.strip_suffix(parent.as_str()).is_some_and(|rest| rest.ends_with('.'))
            },
            _ => false,
        };
        self.is_for_all ||
            self.is_for_opaque && !origin.is_tuple() ||
            self.origins.contains(origin) || self.below.iter().any(is_below)
    }

    fn add(&mut self, origin: ImmutableOrigin) {
        if self.origins.len() < MOST_ORIGINS {
            self.origins.push(origin);
        }
    }

    fn add_source(&mut self, source: &ImmutableOrigin) {
        self.is_for_opaque |= !source.is_tuple();
        self.add(source.clone());
    }

    /// Adds an origin as pages write it. What is none is left out.
    fn add_text(&mut self, text: &str) {
        let (address, is_below) = match text.split_once("://*.") {
            Some((scheme, rest)) => (format!("{scheme}://{rest}"), true),
            None => (text.to_owned(), false),
        };
        let Ok(url) = Url::parse(&address) else {
            return;
        };
        match ImmutableOrigin::new(&url) {
            ImmutableOrigin::Tuple(scheme, Host::Domain(host), port) if is_below => {
                if self.below.len() < MOST_ORIGINS {
                    self.below.push((scheme, host, port));
                }
            },
            origin if origin.is_tuple() && !is_below => self.add(origin),
            _ => {},
        }
    }
}

/// What the header `Permissions-Policy` of a page says, by [`FrameFeature`]. None if it says nothing.
#[derive(Clone, Debug, Default, MallocSizeOf, PartialEq)]
pub struct DeclaredFeatures([Option<Allowlist>; COUNT]);

impl DeclaredFeatures {
    /// `header` is all of them, with commas between, and `origin` that of the page. The header is a
    /// dictionary of <https://www.rfc-editor.org/rfc/rfc9651>, and with a mistake in it, it does
    /// not count at all.
    pub fn parse(header: &str, origin: &ImmutableOrigin) -> Self {
        let mut declared = Self::default();
        let mut rest = Header(header.trim_matches([' ', '\t']));
        while !rest.0.is_empty() {
            let Some((name, allowlist)) = rest.member(origin) else {
                return Self::default();
            };
            if let Some(feature) = FrameFeature::named(name) {
                declared.0[feature as usize] = Some(allowlist);
            }
            rest.skip_space();
            if rest.0.is_empty() {
                break;
            }
            if !rest.take(',') {
                return Self::default();
            }
            rest.skip_space();
            // Nothing may follow the last one, not even a comma.
            if rest.0.is_empty() {
                return Self::default();
            }
        }
        declared
    }

    fn allows(&self, feature: FrameFeature, origin: &ImmutableOrigin) -> bool {
        (self.0[feature as usize].as_ref()).is_none_or(|allowlist| allowlist.matches(origin))
    }
}

/// What is left of the header.
struct Header<'a>(&'a str);

impl<'a> Header<'a> {
    fn skip_space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t']);
    }

    fn take(&mut self, character: char) -> bool {
        let rest = self.0.strip_prefix(character);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn take_while(&mut self, is_part: impl Fn(char) -> bool) -> Option<&'a str> {
        let end = self.0.find(|character| !is_part(character)).unwrap_or(self.0.len());
        let (part, rest) = self.0.split_at(end);
        self.0 = rest;
        (!part.is_empty()).then_some(part)
    }

    fn key(&mut self) -> Option<&'a str> {
        if !self.0.starts_with(|first: char| first.is_ascii_lowercase() || first == '*') {
            return None;
        }
        self.take_while(|character| {
            character.is_ascii_lowercase() ||
                character.is_ascii_digit() ||
                matches!(character, '_' | '-' | '.' | '*')
        })
    }

    /// A name and what it stands for.
    fn member(&mut self, origin: &ImmutableOrigin) -> Option<(&'a str, Allowlist)> {
        let name = self.key()?;
        let mut allowlist = Allowlist::default();
        if self.take('=') {
            if self.take('(') {
                loop {
                    self.0 = self.0.trim_start_matches(' ');
                    if self.take(')') {
                        break;
                    }
                    self.item(&mut allowlist, origin)?;
                    if !self.0.starts_with([' ', ')']) {
                        return None;
                    }
                }
            } else {
                self.item(&mut allowlist, origin)?;
                return Some((name, allowlist));
            }
        }
        self.parameters()?;
        Some((name, allowlist))
    }

    fn item(&mut self, allowlist: &mut Allowlist, origin: &ImmutableOrigin) -> Option<()> {
        match self.bare_item()? {
            Item::Word("*") => allowlist.is_for_all = true,
            Item::Word("self") => allowlist.add(origin.clone()),
            Item::Text(text) => allowlist.add_text(&text),
            Item::Word(_) => {},
        }
        self.parameters()
    }

    fn bare_item(&mut self) -> Option<Item<'a>> {
        if self.take('"') {
            let mut text = String::new();
            let mut characters = self.0.char_indices();
            while let Some((at, character)) = characters.next() {
                match character {
                    '"' => {
                        self.0 = &self.0[at + 1..];
                        return Some(Item::Text(text));
                    },
                    '\\' => match characters.next()?.1 {
                        escaped @ ('"' | '\\') => text.push(escaped),
                        _ => return None,
                    },
                    ' '..='~' => text.push(character),
                    _ => return None,
                }
            }
            return None;
        }
        // Words, numbers and the rest, which mean nothing here.
        let is_part = |character: char| {
            character.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~:/?@".contains(character)
        };
        self.take_while(is_part).map(Item::Word)
    }

    /// Those after an item or a list. None of them matters here.
    fn parameters(&mut self) -> Option<()> {
        while self.take(';') {
            self.0 = self.0.trim_start_matches(' ');
            self.key()?;
            if self.take('=') {
                self.bare_item()?;
            }
        }
        Some(())
    }
}

enum Item<'a> {
    Word(&'a str),
    Text(String),
}

/// What the pages around a frame allow in it. It counts for whatever page is there, so it is kept
/// with who they allow and not with whether.
#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct FrameFeatures([Option<FrameAllowlist>; COUNT]);

#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
struct FrameAllowlist {
    /// By the header of the page around it.
    declared: Allowlist,
    /// By the frame itself.
    frame: Allowlist,
}

impl FrameFeatures {
    /// For a frame with this `allow` in a page. `source` is the origin of the address that the frame
    /// has in the page, and `features` what the pages around that page allow in it.
    ///
    /// <https://w3c.github.io/webappsec-permissions-policy/#algo-define-inherited-policy-in-container>
    pub fn for_frame(
        allow: &str,
        source: &ImmutableOrigin,
        origin: &ImmutableOrigin,
        features: Option<&FrameFeatures>,
        declared: &DeclaredFeatures,
    ) -> Self {
        let mut frame: [Option<Allowlist>; COUNT] = Default::default();
        for directive in allow.split(';') {
            let mut words = directive.split_ascii_whitespace();
            let Some(feature) =
                words.next().and_then(|name| FrameFeature::named(&name.to_ascii_lowercase()))
            else {
                continue;
            };
            let mut allowlist = Allowlist::default();
            let mut words = words.peekable();
            if words.peek().is_none() {
                allowlist.add_source(source);
            }
            for word in words {
                match word.to_ascii_lowercase().as_str() {
                    "*" => allowlist.is_for_all = true,
                    "'self'" => allowlist.add(origin.clone()),
                    "'src'" => allowlist.add_source(source),
                    "'none'" => {},
                    _ => allowlist.add_text(word),
                }
            }
            // The first one counts.
            frame[feature as usize].get_or_insert(allowlist);
        }
        Self(FrameFeature::ALL.map(|feature| {
            is_allowed(feature, origin, features, declared).then(|| FrameAllowlist {
                declared: declared.0[feature as usize].clone().unwrap_or_else(Allowlist::all),
                frame: (frame[feature as usize].take())
                    .unwrap_or_else(|| feature.default_allowlist(origin)),
            })
        }))
    }

    /// Whether a page of this origin may use it in the frame, as far as the pages around it decide.
    pub fn allow(&self, feature: FrameFeature, origin: &ImmutableOrigin) -> bool {
        (self.0[feature as usize].as_ref())
            .is_some_and(|lists| lists.declared.matches(origin) && lists.frame.matches(origin))
    }

    /// Whether a page of any origin that `can_be` in the frame may use it.
    pub fn may_allow(
        &self,
        feature: FrameFeature,
        can_be: impl Fn(&ImmutableOrigin) -> bool,
    ) -> bool {
        self.0[feature as usize].as_ref().is_some_and(|FrameAllowlist { declared, frame }| {
            // Nobody in particular is named, so it is for the page to say.
            let is_open = frame.is_for_all || frame.is_for_opaque || !frame.below.is_empty();
            is_open && *declared != Allowlist::default() ||
                frame.origins.iter().any(|origin| declared.matches(origin) && can_be(origin))
        })
    }

    /// Takes away what the page around the frame does not have itself. The process of that page has
    /// already done so, unless somebody has taken it over.
    pub fn limit(&mut self, may_have: impl Fn(FrameFeature) -> bool) {
        for feature in FrameFeature::ALL {
            if !may_have(feature) {
                self.0[feature as usize] = None;
            }
        }
    }
}

/// Whether a page may use it. `features` is what the pages around it allow, and None for the page of
/// a tab, and `declared` its own header.
pub fn is_allowed(
    feature: FrameFeature,
    origin: &ImmutableOrigin,
    features: Option<&FrameFeatures>,
    declared: &DeclaredFeatures,
) -> bool {
    features.is_none_or(|features| features.allow(feature, origin)) &&
        declared.allows(feature, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use FrameFeature::{
        Camera, DeferredFetch, DeferredFetchMinimal, DisplayCapture, Fullscreen, Geolocation,
        Microphone, SyncXhr,
    };

    fn origin(address: &str) -> ImmutableOrigin {
        ImmutableOrigin::new(&Url::parse(address).unwrap())
    }

    fn frame(allow: &str, header: &str) -> FrameFeatures {
        let top = origin("https://top.test/");
        let declared = DeclaredFeatures::parse(header, &top);
        FrameFeatures::for_frame(allow, &origin("https://call.test/a"), &top, None, &declared)
    }

    fn who(features: &FrameFeatures, feature: FrameFeature) -> Vec<&'static str> {
        let mut who = vec!["https://top.test/", "https://call.test/", "https://a.call.test/"];
        who.push("https://evilcall.test/");
        who.retain(|address| features.allow(feature, &origin(address)));
        who
    }

    #[test]
    fn frames_get_what_they_are_given() {
        const TOP: &str = "https://top.test/";
        const CALL: &str = "https://call.test/";
        const BELOW: &str = "https://a.call.test/";
        for (allow, expected) in [
            ("", vec![TOP]),
            ("camera", vec![CALL]),
            ("fullscreen; CAMERA 'src'", vec![CALL]),
            ("camera 'self' https://call.test/x", vec![TOP, CALL]),
            ("camera https://*.call.test", vec![BELOW]),
            ("camera http://call.test https://call.test:444 nonsense", vec![]),
            ("camera 'none'", vec![]),
            ("camera 'none'; camera *", vec![]),
            ("camera *", vec![TOP, CALL, BELOW, "https://evilcall.test/"]),
        ] {
            assert_eq!(who(&frame(allow, ""), Camera), expected, "{allow}");
            assert_eq!(who(&frame(allow, ""), Microphone), [TOP], "{allow}");
        }
        // The header of the page has a say about both.
        assert_eq!(who(&frame("camera", "camera=(self)"), Camera), [] as [&str; 0]);
        assert_eq!(who(&frame("camera", r#"camera=("https://call.test")"#), Camera), [] as [&str; 0]);
        let both = r#"camera=(self "https://call.test")"#;
        assert_eq!(who(&frame("camera *", both), Camera), [TOP, CALL]);
        assert_eq!(who(&frame("camera *", "camera=()"), Camera), [] as [&str; 0]);
    }

    #[test]
    fn inner_frames_cannot_have_more() {
        let top = origin("https://top.test/");
        let call = origin("https://call.test/");
        let inner = |outer: &FrameFeatures| {
            let nothing = DeclaredFeatures::default();
            FrameFeatures::for_frame("camera *", &top, &call, Some(outer), &nothing)
        };
        assert!(!inner(&frame("", "")).allow(Camera, &top));
        assert!(!frame("", "").allow(Geolocation, &call));
        assert!(frame("geolocation", "").allow(Geolocation, &call));
        assert!(!frame("geolocation", "geolocation=(self)").allow(Geolocation, &call));
        let mut allowed = inner(&frame("camera", ""));
        assert!(allowed.allow(Camera, &top));
        assert!(!allowed.allow(Microphone, &call));
        allowed.limit(|feature| feature != Camera);
        assert!(!allowed.allow(Camera, &top));
    }

    #[test]
    fn pages_without_an_origin() {
        let top = origin("https://top.test/");
        let sandboxed = ImmutableOrigin::new_opaque();
        let features = |allow| {
            FrameFeatures::for_frame(allow, &sandboxed, &top, None, &DeclaredFeatures::default())
        };
        assert!(features("camera").allow(Camera, &sandboxed));
        // It is another one for each page that the frame gets.
        assert!(features("camera").allow(Camera, &ImmutableOrigin::new_opaque()));
        assert!(!features("camera").allow(Camera, &top));
        assert!(!features("camera 'self'").allow(Camera, &sandboxed));
        assert!(features("camera *").allow(Camera, &ImmutableOrigin::new_opaque()));
        assert!(!features("").allow(Camera, &sandboxed));
    }

    #[test]
    fn full_screen_and_late_requests() {
        const TOP: &str = "https://top.test/";
        const CALL: &str = "https://call.test/";
        let all = [TOP, CALL, "https://a.call.test/", "https://evilcall.test/"];
        let nobody: [&str; 0] = [];
        let nothing = frame("", "");
        assert_eq!(who(&nothing, Fullscreen), [TOP]);
        assert_eq!(who(&nothing, DeferredFetch), [TOP]);
        // Those that all frames have.
        assert_eq!(who(&nothing, DeferredFetchMinimal), all);
        assert_eq!(who(&nothing, SyncXhr), all);
        assert_eq!(who(&frame("", "sync-xhr=()"), SyncXhr), nobody);
        assert_eq!(who(&frame("sync-xhr 'none'", ""), SyncXhr), nobody);
        assert!(nothing.allow(DeferredFetchMinimal, &ImmutableOrigin::new_opaque()));
        assert!(!nothing.allow(DeferredFetch, &ImmutableOrigin::new_opaque()));
        // What `allowfullscreen` adds comes last, so that `allow` counts.
        assert_eq!(who(&frame("camera; fullscreen *", ""), Fullscreen), all);
        assert_eq!(who(&frame("fullscreen 'none'; fullscreen *", ""), Fullscreen), nobody);
        assert_eq!(who(&frame("fullscreen *", "fullscreen=()"), Fullscreen), nobody);
        assert_eq!(who(&frame("fullscreen *", "fullscreen=(self)"), Fullscreen), [TOP]);
        let header = "deferred-fetch=(), deferred-fetch-minimal=()";
        for feature in [DeferredFetch, DeferredFetchMinimal] {
            assert_eq!(who(&frame("deferred-fetch; deferred-fetch-minimal", header), feature), nobody);
            let declared = DeclaredFeatures::parse(header, &origin(TOP));
            assert!(!is_allowed(feature, &origin(TOP), None, &declared));
            assert!(is_allowed(feature, &origin(TOP), None, &DeclaredFeatures::default()));
        }
    }

    #[test]
    fn headers() {
        let top = origin("https://top.test/");
        let call = origin("https://call.test/");
        let read = |header: &str| {
            let declared = DeclaredFeatures::parse(header, &top);
            [Camera, Microphone, DisplayCapture].map(|feature| {
                (declared.allows(feature, &top), declared.allows(feature, &call))
            })
        };
        const ALL: (bool, bool) = (true, true);
        const OWN: (bool, bool) = (true, false);
        const NONE: (bool, bool) = (false, false);
        for (header, expected) in [
            ("", [ALL, ALL, ALL]),
            ("camera=()", [NONE, ALL, ALL]),
            ("camera=self,microphone=*, display-capture=( )", [OWN, ALL, NONE]),
            ("geolocation=(self \"https://a.test\"), camera=(self);report-to=main", [OWN, ALL, ALL]),
            ("camera=(self \"https://call.test\";a=1), microphone=()", [ALL, NONE, ALL]),
            ("camera=(), camera=*", [ALL, ALL, ALL]),
            ("camera, microphone=(src)", [NONE, NONE, ALL]),
            // Mistakes, which make all of it void.
            ("camera=(), microphone 'none'", [ALL, ALL, ALL]),
            ("camera=(self", [ALL, ALL, ALL]),
            ("camera=(\"https://call.test)", [ALL, ALL, ALL]),
            ("camera=(),", [ALL, ALL, ALL]),
            ("camera=(self\"x\")", [ALL, ALL, ALL]),
            ("camera 'none'; microphone 'none'", [ALL, ALL, ALL]),
            ("camera=()\u{e4}", [ALL, ALL, ALL]),
        ] {
            assert_eq!(read(header), expected, "{header}");
        }
    }
}
