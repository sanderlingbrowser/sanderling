/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Implementation of cookie creation and matching as specified by
//! <http://tools.ietf.org/html/rfc6265>

use std::borrow::ToOwned;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::SystemTime;

use cookie::{Cookie, SameSite};
use log::{Level, debug, log_enabled};
use malloc_size_of_derive::MallocSizeOf;
use net_traits::cookie_context::{CookieContext, CookiePartition, SameSiteAccess};
use net_traits::cookie_text::{parse_cookie, parse_date};
use net_traits::pub_domains::is_pub_domain;
use net_traits::{CookieSource, ends_with_ignore_ascii_case};
use serde::{Deserialize, Serialize};
use servo_url::{Host, ServoUrl};
use time::{Duration, OffsetDateTime};

/// A stored cookie that wraps the definition in cookie-rs. This is used to implement
/// various behaviours defined in the spec that rely on an associated request URL,
/// which cookie-rs and hyper's header parsing do not support.
#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct ServoCookie {
    #[serde(with = "as_text")]
    pub cookie: Cookie<'static>,
    pub host_only: bool,
    pub persistent: bool,
    pub creation_time: SystemTime,
    pub last_access: SystemTime,
    pub expiry_time: Option<SystemTime>,
    /// Added for Sanderling: for a cookie with `Partitioned`, the frames that it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<CookiePartition>,
}

/// Added for Sanderling: how cookies are kept. It can read all that it writes, also those without a
/// name, unlike the `cookie` crate.
mod as_text {
    use cookie::Cookie;
    use net_traits::cookie_text::parse_cookie;
    use serde::de::{Deserialize, Deserializer, Error};
    use serde::ser::Serializer;

    pub(super) fn serialize<S: Serializer>(
        cookie: &Cookie<'static>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(cookie)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Cookie<'static>, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_cookie(&text).ok_or_else(|| D::Error::custom("not a cookie"))
    }
}

/// Added for Sanderling: whether nobody on the way can read or change what is sent. For developers
/// that includes this computer, as in Chromium.
pub(crate) fn is_secure(url: &ServoUrl) -> bool {
    url.is_secure_scheme() ||
        match url.host() {
            Some(Host::Domain(name)) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                name == "localhost" || name.ends_with(".localhost")
            },
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        }
}

impl ServoCookie {
    pub fn from_cookie_string(
        cookie_str: &str,
        request: &ServoUrl,
        source: CookieSource,
    ) -> Option<ServoCookie> {
        let cookie = parse_cookie(cookie_str)?;
        ServoCookie::new_wrapped(cookie, request, source)
    }

    /// Steps 6-22 from <https://www.ietf.org/archive/id/draft-ietf-httpbis-rfc6265bis-15.html#name-storage-model>
    pub fn new_wrapped(
        mut cookie: Cookie<'static>,
        request: &ServoUrl,
        source: CookieSource,
    ) -> Option<ServoCookie> {
        // Added for Sanderling. The same limits as in other browsers.
        if cookie.name().len() + cookie.value().len() > 4096 {
            return None;
        }
        if cookie.path().is_some_and(|path| path.len() > 1024) {
            cookie.unset_path();
        }

        let persistent;
        let expiry_time;

        // Step 6. If the cookie-attribute-list contains an attribute with an attribute-name of "Max-Age":
        if let Some(max_age) = cookie.max_age() {
            // 1. Set the cookie's persistent-flag to true.
            persistent = true;

            // The user agent MUST limit the maximum value of the Max-Age attribute.
            // The limit SHOULD NOT be greater than 400 days (34560000 seconds) in the future.
            let clamped_max_age = max_age.min(Duration::seconds(34_560_000));

            // 2. Set the cookie's expiry-time to attribute-value of the last
            // attribute in the cookie-attribute-list with an attribute-name of "Max-Age".
            expiry_time = Some(SystemTime::now() + clamped_max_age);
            cookie.set_max_age(clamped_max_age);
            // cookie-rs doesn't seem to mirror the max-age value to expiry and vice versa so we do explicitly
            cookie.set_expires(Some(OffsetDateTime::now_utc() + clamped_max_age));
        }
        // Otherwise, if the cookie-attribute-list contains an attribute with an attribute-name of "Expires":
        else if let Some(date_time) = cookie.expires_datetime() {
            // 1. Set the cookie's persistent-flag to true.
            persistent = true;

            // The user agent MUST limit the maximum value of the Expires attribute.
            // The limit SHOULD NOT be greater than 400 days (34560000 seconds) in the future.
            let clamped_date_time =
                date_time.min(OffsetDateTime::now_utc() + Duration::seconds(34_560_000));

            // 2. Set the cookie's expiry-time to attribute-value of the last attribute in the
            // cookie-attribute-list with an attribute-name of "Expires".
            expiry_time = Some(clamped_date_time.into());
            cookie.set_expires(Some(clamped_date_time));
            // cookie-rs doesn't seem to mirror the max-age value to expiry and vice versa so we do explicitly
            cookie.set_max_age(Some(clamped_date_time - OffsetDateTime::now_utc()));
        }
        //  Otherwise:
        else {
            // 1. Set the cookie's persistent-flag to false.
            persistent = false;

            // 2. Set the cookie's expiry-time to the latest representable date.
            expiry_time = None;
        }

        let url_host = request.host_str().unwrap_or("");

        // Step 7. If the cookie-attribute-list contains an attribute with an attribute-name of "Domain":
        let mut domain = if let Some(domain) = cookie.domain() {
            // 1. Let the domain-attribute be the attribute-value of the last attribute in the
            // cookie-attribute-list [..]
            // NOTE: This is done by the cookie crate
            // Lower case is added for Sanderling.
            domain.to_ascii_lowercase()
        }
        // Otherwise:
        else {
            // 1. Let the domain-attribute be the empty string.
            String::new()
        };

        // TODO Step 8. If the domain-attribute contains a character that is not in the range of [USASCII] characters,
        // abort these steps and ignore the cookie entirely.
        // NOTE: (is this done by the cookies crate?)

        // Step 9. If the user agent is configured to reject "public suffixes" and the domain-attribute
        // is a public suffix:
        if is_pub_domain(&domain) {
            // 1. If the domain-attribute is identical to the canonicalized request-host:
            if domain == url_host {
                // 1. Let the domain-attribute be the empty string.
                domain = String::new();
            }
            //  Otherwise:
            else {
                // 1.Abort these steps and ignore the cookie entirely.
                return None;
            }
        }

        // Step 10. If the domain-attribute is non-empty:
        let host_only;
        if !domain.is_empty() {
            // 1. If the canonicalized request-host does not domain-match the domain-attribute:
            if !ServoCookie::domain_match(url_host, &domain) {
                // 1. Abort these steps and ignore the cookie entirely.
                return None;
            } else {
                // 1. Set the cookie's host-only-flag to false.
                host_only = false;

                // 2. Set the cookie's domain to the domain-attribute.
                cookie.set_domain(domain);
            }
        }
        // Otherwise:
        else {
            // 1. Set the cookie's host-only-flag to true.
            host_only = true;

            // 2. Set the cookie's domain to the canonicalized request-host.
            cookie.set_domain(url_host.to_owned());
        };

        // Step 11. If the cookie-attribute-list contains an attribute with an attribute-name of "Path",
        // set the cookie's path to attribute-value of the last attribute in the cookie-attribute-list
        // with both an attribute-name of "Path" and an attribute-value whose length is no more than 1024 octets.
        // Otherwise, set the cookie's path to the default-path of the request-uri.
        let mut has_path_specified = true;
        let mut path = cookie
            .path()
            .unwrap_or_else(|| {
                has_path_specified = false;
                ""
            })
            .to_owned();
        // TODO: Why do we do this?
        if !path.starts_with('/') {
            path = ServoCookie::default_path(request.path()).to_string();
        }
        cookie.set_path(path);

        // Step 12. If the cookie-attribute-list contains an attribute with an attribute-name of "Secure",
        // set the cookie's secure-only-flag to true. Otherwise, set the cookie's secure-only-flag to false.
        let secure_only = cookie.secure().unwrap_or(false);

        // Step 13. If the request-uri does not denote a "secure" connection (as defined by the user agent),
        // and the cookie's secure-only-flag is true, then abort these steps and ignore the cookie entirely.
        if secure_only && !is_secure(request) {
            return None;
        }

        // Step 14. If the cookie-attribute-list contains an attribute with an attribute-name of "HttpOnly",
        // set the cookie's http-only-flag to true. Otherwise, set the cookie's http-only-flag to false.
        let http_only = cookie.http_only().unwrap_or(false);

        // Step 15. If the cookie was received from a "non-HTTP" API and the cookie's
        // http-only-flag is true, abort these steps and ignore the cookie entirely.
        if http_only && source == CookieSource::NonHTTP {
            return None;
        }

        // TODO: Step 16, Ignore cookies from insecure request uris based on existing cookies

        // Steps 17-19 depend on who asks. See `allowed_in`.
        // Added for Sanderling, as in Chromium: sites have to send these encrypted.
        let is_for_others = cookie.same_site() == Some(SameSite::None);
        if (is_for_others || cookie.partitioned().unwrap_or(false)) && !secure_only {
            return None;
        }

        // Step 20. If the cookie-name begins with a case-insensitive match for the string "__Secure-",
        // abort these steps and ignore the cookie entirely unless the cookie's secure-only-flag is true.
        let has_case_insensitive_prefix = |value: &str, prefix: &str| {
            value
                .get(..prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        };
        if has_case_insensitive_prefix(cookie.name(), "__Secure-") &&
            !cookie.secure().unwrap_or(false)
        {
            return None;
        }

        // Added for Sanderling: these also promise that no script has set them.
        if (has_case_insensitive_prefix(cookie.name(), "__Http-") ||
            has_case_insensitive_prefix(cookie.name(), "__Host-Http-")) &&
            !(secure_only && http_only)
        {
            return None;
        }

        // Step 21. If the cookie-name begins with a case-insensitive match for the string "__Host-",
        // abort these steps and ignore the cookie entirely unless the cookie meets all the following criteria:
        if has_case_insensitive_prefix(cookie.name(), "__Host-") {
            // 1. The cookie's secure-only-flag is true.
            if !secure_only {
                return None;
            }

            // 2. The cookie's host-only-flag is true.
            if !host_only {
                return None;
            }

            // 3. The cookie-attribute-list contains an attribute with an attribute-name of "Path",
            // and the cookie's path is /.
            if !has_path_specified || !cookie.path().is_some_and(|path| path == "/") {
                return None;
            }
        }

        // Step 22. If the cookie-name is empty and either of the following conditions are true,
        // abort these steps and ignore the cookie entirely:
        if cookie.name().is_empty() {
            // 1. the cookie-value begins with a case-insensitive match for the string "__Secure-"
            if has_case_insensitive_prefix(cookie.value(), "__Http-") {
                return None;
            }
            if has_case_insensitive_prefix(cookie.value(), "__Secure-") {
                return None;
            }

            // 2. the cookie-value begins with a case-insensitive match for the string "__Host-"
            if has_case_insensitive_prefix(cookie.value(), "__Host-") {
                return None;
            }
        }

        Some(ServoCookie {
            cookie,
            host_only,
            persistent,
            creation_time: SystemTime::now(),
            last_access: SystemTime::now(),
            expiry_time,
            partition: None,
        })
    }

    /// Added for Sanderling: whether it may be set by who asks, and for whom it then is.
    pub fn allowed_in(mut self, context: &CookieContext) -> Option<Self> {
        if !context.may_set_all && self.cookie.same_site() != Some(SameSite::None) {
            return None;
        }
        if self.cookie.partitioned().unwrap_or(false) {
            self.partition.clone_from(&context.partition);
        }
        Some(self)
    }

    /// Added for Sanderling: whether who asks may have it.
    pub fn is_for(&self, context: &CookieContext) -> bool {
        /// Sign-ins that come back with a form have this long.
        const NEW: std::time::Duration = std::time::Duration::from_secs(120);

        if self.partition.is_some() && self.partition != context.partition {
            return false;
        }
        match self.cookie.same_site() {
            Some(SameSite::None) => true,
            Some(SameSite::Lax) => context.access >= SameSiteAccess::Lax,
            Some(SameSite::Strict) => context.access == SameSiteAccess::Strict,
            None => {
                context.access >= SameSiteAccess::Lax ||
                    context.access == SameSiteAccess::LaxWithForm &&
                        self.creation_time.elapsed().is_ok_and(|age| age < NEW)
            },
        }
    }

    pub fn touch(&mut self) {
        self.last_access = SystemTime::now();
    }

    pub fn set_expiry_time_in_past(&mut self) {
        self.expiry_time = Some(SystemTime::UNIX_EPOCH)
    }

    /// <http://tools.ietf.org/html/rfc6265#section-5.1.4>
    pub fn default_path(request_path: &str) -> &str {
        // Step 2
        if !request_path.starts_with('/') {
            return "/";
        }

        // Step 3
        let rightmost_slash_idx = request_path.rfind('/').unwrap();
        if rightmost_slash_idx == 0 {
            // There's only one slash; it's the first character
            return "/";
        }

        // Step 4
        &request_path[..rightmost_slash_idx]
    }

    /// <http://tools.ietf.org/html/rfc6265#section-5.1.4>
    pub fn path_match(request_path: &str, cookie_path: &str) -> bool {
        // A request-path path-matches a given cookie-path if at least one of
        // the following conditions holds:

        // The cookie-path and the request-path are identical.
        request_path == cookie_path ||
            (request_path.starts_with(cookie_path) &&
                (
                    // The cookie-path is a prefix of the request-path, and the last
                    // character of the cookie-path is %x2F ("/").
                    cookie_path.ends_with('/') ||
            // The cookie-path is a prefix of the request-path, and the first
            // character of the request-path that is not included in the cookie-
            // path is a %x2F ("/") character.
            request_path[cookie_path.len()..].starts_with('/')
                ))
    }

    /// <http://tools.ietf.org/html/rfc6265#section-5.1.3>
    pub fn domain_match(string: &str, domain_string: &str) -> bool {
        string.eq_ignore_ascii_case(domain_string) ||
            (ends_with_ignore_ascii_case(string, domain_string) &&
                string.as_bytes()[string.len() - domain_string.len() - 1] == b'.' &&
                string.parse::<Ipv4Addr>().is_err() &&
                string.parse::<Ipv6Addr>().is_err())
    }

    /// <http://tools.ietf.org/html/rfc6265#section-5.4> step 1
    pub fn appropriate_for_url(&self, url: &ServoUrl, source: CookieSource) -> bool {
        if log_enabled!(Level::Debug) {
            debug!(
                " === SENT COOKIE : {} {} {:?} {:?}",
                self.cookie.name(),
                self.cookie.value(),
                self.cookie.domain(),
                self.cookie.path()
            );
        }

        let domain = url.host_str();
        // Either: The cookie's host-only-flag is true and the canonicalized host of the
        // retrieval's URI is identical to the cookie's domain
        // Or: The cookie's host-only-flag is false and the canonicalized host of the
        // retrieval's URI domain-matches the cookie's domain
        if self.host_only {
            if self.cookie.domain() != domain {
                return false;
            }
        } else if let (Some(domain), Some(cookie_domain)) = (domain, &self.cookie.domain()) &&
            !ServoCookie::domain_match(domain, cookie_domain)
        {
            return false;
        }

        // The retrieval's URI's path path-matches the cookie's path.
        if let Some(cookie_path) = self.cookie.path() &&
            !ServoCookie::path_match(url.path(), cookie_path)
        {
            return false;
        }

        // If the cookie's secure-only-flag is true, then the retrieval's URI must denote a "secure" connection
        if self.cookie.secure().unwrap_or(false) && !is_secure(url) {
            return false;
        }

        // If the cookie's http-only-flag is true, then exclude the cookie if the retrieval's type is "non-HTTP"
        if self.cookie.http_only().unwrap_or(false) && source == CookieSource::NonHTTP {
            return false;
        }
        true
    }

    /// <https://www.ietf.org/archive/id/draft-ietf-httpbis-rfc6265bis-20.html#name-dates>
    pub fn parse_date(string: &str) -> Option<OffsetDateTime> {
        parse_date(string)
    }

    /// Returns true if the slice only contains bytes that are safe to use in cookie strings.
    /// Rejects 0x7f, and values < 0x1f except 0x09
    /// <https://www.ietf.org/archive/id/draft-ietf-httpbis-rfc6265bis-15.html#section-5.6-6>
    pub fn is_valid_name_or_value(bytes: &[u8]) -> bool {
        !bytes
            .iter()
            .any(|c| *c == 0x7f || (*c <= 0x1f && *c != 0x09))
    }
}
