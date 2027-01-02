/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: which cookies a page or a request may have, by where it is. This decides
//! about `SameSite` and `Partitioned`, the way Chromium does.

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_url::origin::EXTENSION_SCHEME;
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::pub_domains::is_same_site;
use crate::request::{Origin, Request, RequestBuilder};

/// Where a page is: in a tab of its own, or in the frame of others.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct FramePlace {
    /// The origin of the page that has the tab.
    pub top: ImmutableOrigin,
    /// Whether any page from there down to this one is from another site than the tab's.
    pub is_foreign: bool,
}

impl FramePlace {
    /// The place of a page with this origin, by that of the page around it, if there is one.
    pub fn of_page(origin: &ImmutableOrigin, parent: Option<&FramePlace>) -> Self {
        match parent {
            Some(parent) => Self {
                top: parent.top.clone(),
                is_foreign: parent.is_foreign || !is_same_site(&parent.top, origin),
            },
            None => Self {
                top: origin.clone(),
                is_foreign: !origin.is_tuple(),
            },
        }
    }
}

/// The cookies that are set in frames of this tab with `Partitioned` are only for such frames.
#[derive(Clone, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct CookiePartition {
    pub top_level_site: String,
    pub has_cross_site_ancestor: bool,
}

impl CookiePartition {
    fn new(top: &ImmutableOrigin, has_cross_site_ancestor: bool) -> Option<Self> {
        let ImmutableOrigin::Tuple(scheme, host, _) = top else {
            return None;
        };
        let host = host.to_string();
        Some(Self {
            top_level_site: format!("{scheme}://{}", crate::pub_domains::reg_suffix(&host)),
            has_cross_site_ancestor,
        })
    }
}

/// How close to the site a request comes from. The later ones include those before them.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, Ord, PartialEq, PartialOrd, Serialize,
)]
pub enum SameSiteAccess {
    /// Another site asks: only `SameSite=None`.
    CrossSite,
    /// Another site opens a page of this one by sending a form. Cookies that say nothing about
    /// `SameSite` are included for their first two minutes, for the way back from a sign-in.
    LaxWithForm,
    /// Another site opens a page of this one: all but `SameSite=Strict`.
    Lax,
    /// The site itself.
    Strict,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CookieContext {
    pub access: SameSiteAccess,
    /// Whether cookies can be set that are not `SameSite=None`.
    pub may_set_all: bool,
    pub partition: Option<CookiePartition>,
}

impl CookieContext {
    /// For the browser itself and for extensions.
    pub fn unrestricted() -> Self {
        Self {
            access: SameSiteAccess::Strict,
            may_set_all: true,
            partition: None,
        }
    }

    /// For the scripts of a page with this address, and for the files that a page loads from it.
    pub fn for_place(place: &FramePlace, url: &ServoUrl) -> Self {
        if is_extension(&place.top) {
            return Self::unrestricted();
        }
        let is_foreign = place.is_foreign || !is_same_site(&place.top, &origin_of(url));
        Self {
            access: if is_foreign {
                SameSiteAccess::CrossSite
            } else {
                SameSiteAccess::Strict
            },
            may_set_all: !is_foreign,
            partition: CookiePartition::new(&place.top, is_foreign),
        }
    }

    /// For the address that the request is at now. As in Chromium, earlier ones that have led to it
    /// do not count: too many sign-ins go through other sites.
    pub fn for_request(request: &Request) -> Self {
        let client = request.client.as_ref();
        let origin = client.map_or(&request.origin, |client| &client.origin);
        let mut context = Self::new(
            &request.current_url(),
            origin,
            client.and_then(|client| client.frame_place.as_ref()),
            request
                .is_navigation_request()
                .then(|| Navigation {
                    is_in_frame: client.is_some_and(|client| client.is_nested_browsing_context),
                    is_from_user: is_from_user(&request.headers),
                    is_safe: request.method.is_safe(),
                }),
        );
        if let Some(passed_on) = &request.passed_on {
            context.access = context.access.min(passed_on.most_cookies);
        }
        context
    }

    /// The same for a request that is not for a page.
    pub fn for_request_builder(request: &RequestBuilder) -> Self {
        let client = request.client.as_ref();
        let origin = client.map_or(&request.origin, |client| &client.origin);
        let place = client.and_then(|client| client.frame_place.as_ref());
        Self::new(&request.url, origin, place, None)
    }

    fn new(
        url: &ServoUrl,
        starter: &Origin,
        place: Option<&FramePlace>,
        navigation: Option<Navigation>,
    ) -> Self {
        // Without a page, the browser itself wants something.
        let Origin::Origin(starter) = starter else {
            return Self::unrestricted();
        };
        if is_extension(starter) {
            return Self::unrestricted();
        }
        let to = origin_of(url);
        let is_from_site = is_same_site(starter, &to);
        match navigation {
            Some(navigation) if !navigation.is_in_frame => Self {
                access: if navigation.is_from_user || is_from_site {
                    SameSiteAccess::Strict
                } else if navigation.is_safe {
                    SameSiteAccess::Lax
                } else {
                    SameSiteAccess::LaxWithForm
                },
                may_set_all: true,
                partition: CookiePartition::new(&to, false),
            },
            Some(_) => {
                let Some(place) = place else {
                    return Self::cross_site();
                };
                let mut context = Self::for_place(place, url);
                if !is_from_site {
                    context.access = SameSiteAccess::CrossSite;
                }
                context
            },
            None => match place {
                Some(place) => Self::for_place(place, url),
                None if is_from_site => Self::for_place(&FramePlace::of_page(starter, None), url),
                None => Self::cross_site(),
            },
        }
    }

    fn cross_site() -> Self {
        Self {
            access: SameSiteAccess::CrossSite,
            may_set_all: false,
            partition: None,
        }
    }
}

/// What the server has to know of a request for a page that a service worker passes on with
/// `fetch(event.request)`. Without it, a form that another site sends would look like one of the
/// site's own.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct PassedOn {
    /// No more cookies go along than whoever opened the page could send.
    pub most_cookies: SameSiteAccess,
    /// The headers `Origin` and `Sec-Fetch-Site` that the request for the page would have had.
    pub origin: Option<Vec<u8>>,
    pub site: Option<Vec<u8>>,
}

struct Navigation {
    is_in_frame: bool,
    is_from_user: bool,
    is_safe: bool,
}

/// Whether the person opened this address with the browser itself. The browser notes that in the
/// header, which pages cannot set.
pub fn is_from_user(headers: &http::HeaderMap) -> bool {
    headers
        .get("Sec-Fetch-Site")
        .is_some_and(|value| value == "none")
}

/// Extensions may only ask sites that the user has allowed them to, and count as part of those.
fn is_extension(origin: &ImmutableOrigin) -> bool {
    matches!(origin, ImmutableOrigin::Tuple(scheme, ..) if scheme == EXTENSION_SCHEME)
}

/// Web sockets belong to the site of the pages.
fn origin_of(url: &ServoUrl) -> ImmutableOrigin {
    match url.origin() {
        ImmutableOrigin::Tuple(scheme, host, port) => {
            let scheme = match &*scheme {
                "ws" => "http".to_owned(),
                "wss" => "https".to_owned(),
                _ => scheme,
            };
            ImmutableOrigin::Tuple(scheme, host, port)
        },
        opaque => opaque,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(address: &str) -> ImmutableOrigin {
        ServoUrl::parse(address).unwrap().origin()
    }

    fn load(from: &str, place: Option<FramePlace>, to: &str) -> CookieContext {
        CookieContext::new(
            &ServoUrl::parse(to).unwrap(),
            &Origin::Origin(origin(from)),
            place.as_ref(),
            None,
        )
    }

    #[test]
    fn requests_of_pages() {
        let top = FramePlace::of_page(&origin("https://a.shop.test/"), None);
        let own = load("https://a.shop.test", Some(top.clone()), "https://b.shop.test/x");
        assert_eq!(own.access, SameSiteAccess::Strict);
        let socket = load("https://a.shop.test", Some(top.clone()), "wss://b.shop.test/x");
        assert_eq!(socket, own);
        let other = load("https://a.shop.test", Some(top.clone()), "https://bank.test/x");
        assert_eq!(other.access, SameSiteAccess::CrossSite);
        assert!(!other.may_set_all);
        let partition = other.partition.unwrap();
        assert_eq!(partition.top_level_site, "https://shop.test");
        assert!(partition.has_cross_site_ancestor);
        // Without encryption it counts as another site.
        let plain = load("https://a.shop.test", Some(top), "http://a.shop.test/x");
        assert_eq!(plain.access, SameSiteAccess::CrossSite);
    }

    #[test]
    fn requests_of_frames() {
        let top = FramePlace::of_page(&origin("https://shop.test/"), None);
        let frame = FramePlace::of_page(&origin("https://bank.test/"), Some(&top));
        let own = load("https://bank.test", Some(frame.clone()), "https://bank.test/x");
        assert_eq!(own.access, SameSiteAccess::CrossSite);
        // Another site is in between.
        let inner = FramePlace::of_page(&origin("https://shop.test/"), Some(&frame));
        let own = load("https://shop.test", Some(inner), "https://shop.test/x");
        assert_eq!(own.access, SameSiteAccess::CrossSite);
    }

    #[test]
    fn opening_pages() {
        let open = |from: &str, is_from_user, is_safe| {
            let navigation = Navigation {
                is_in_frame: false,
                is_from_user,
                is_safe,
            };
            CookieContext::new(
                &ServoUrl::parse("https://bank.test/x").unwrap(),
                &Origin::Origin(origin(from)),
                None,
                Some(navigation),
            )
        };
        assert_eq!(open("https://www.bank.test", false, false).access, SameSiteAccess::Strict);
        assert_eq!(open("https://shop.test", false, true).access, SameSiteAccess::Lax);
        assert_eq!(open("https://shop.test", false, false).access, SameSiteAccess::LaxWithForm);
        assert_eq!(open("https://shop.test", true, true).access, SameSiteAccess::Strict);
        assert!(open("https://shop.test", false, false).may_set_all);
    }

    #[test]
    fn extensions_count_as_part_of_the_site() {
        let context = load("chrome-extension://abc", None, "https://bank.test/x");
        assert_eq!(context, CookieContext::unrestricted());
    }
}
