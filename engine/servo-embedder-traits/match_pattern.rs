/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: extension match patterns, such as `https://*.example.com/news/*`.
//! <https://developer.chrome.com/docs/extensions/develop/concepts/match-patterns>

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MatchPattern {
    scheme: Scheme,
    host: Host,
    port: Option<u16>,
    /// With `*` for any run of characters. Matched against the path and the query.
    path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Scheme {
    /// `<all_urls>`: http, https or file.
    All,
    /// `*`: http or https.
    Web,
    Exactly(String),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Host {
    Any,
    Exactly(String),
    /// The host itself or any subdomain of it.
    Under(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidMatchPattern {
    Scheme,
    Host,
    Port,
    Path,
}

impl fmt::Display for InvalidMatchPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scheme => "the scheme must be *, http, https, ws, wss, file or chrome-extension",
            Self::Host => "the host can only have * alone or as its first part",
            Self::Port => "the port must be * or a number",
            Self::Path => "there is no path",
        })
    }
}

impl std::error::Error for InvalidMatchPattern {}

impl FromStr for MatchPattern {
    type Err = InvalidMatchPattern;

    fn from_str(pattern: &str) -> Result<Self, Self::Err> {
        if pattern == "<all_urls>" {
            return Ok(Self {
                scheme: Scheme::All,
                host: Host::Any,
                port: None,
                path: "/*".into(),
            });
        }
        let (scheme, rest) = pattern.split_once("://").ok_or(InvalidMatchPattern::Scheme)?;
        let scheme = match scheme {
            "*" => Scheme::Web,
            "http" | "https" | "ws" | "wss" | "file" | "chrome-extension" => {
                Scheme::Exactly(scheme.into())
            },
            _ => return Err(InvalidMatchPattern::Scheme),
        };
        let path_start = rest.find('/').ok_or(InvalidMatchPattern::Path)?;
        let (authority, path) = rest.split_at(path_start);

        let (host, port) = match authority.rsplit_once(':') {
            // An IPv6 address without a port also has colons.
            Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
            _ => (authority, None),
        };
        let port = match port {
            None | Some("*") => None,
            Some(port) => Some(port.parse().map_err(|_| InvalidMatchPattern::Port)?),
        };
        let is_file = scheme == Scheme::Exactly("file".into());
        let host = match host {
            "*" => Host::Any,
            "" if is_file => Host::Any,
            "" => return Err(InvalidMatchPattern::Host),
            _ => {
                let (name, under) = match host.strip_prefix("*.") {
                    Some(name) => (name, true),
                    None => (host, false),
                };
                if name.contains('*') {
                    return Err(InvalidMatchPattern::Host);
                }
                // The same normal form that `Url` uses, for upper case and other alphabets.
                let name = url::Host::parse(name)
                    .map_err(|_| InvalidMatchPattern::Host)?
                    .to_string();
                if under { Host::Under(name) } else { Host::Exactly(name) }
            },
        };
        Ok(Self { scheme, host, port, path: path.into() })
    }
}

impl MatchPattern {
    pub fn matches(&self, url: &Url) -> bool {
        self.matches_site(url) &&
            match url.query() {
                Some(query) => {
                    matches_wildcards(&self.path, &format!("{}?{query}", url.path()), false)
                },
                None => matches_wildcards(&self.path, url.path(), false),
            }
    }

    /// Whether the pattern has the site of this URL, whatever its path is.
    pub fn matches_site(&self, url: &Url) -> bool {
        let scheme = url.scheme();
        let scheme_matches = match &self.scheme {
            Scheme::All => matches!(scheme, "http" | "https" | "file"),
            Scheme::Web => matches!(scheme, "http" | "https"),
            Scheme::Exactly(expected) => scheme == expected,
        };
        let host = url.host_str().unwrap_or_default();
        let host_matches = match &self.host {
            Host::Any => true,
            Host::Exactly(expected) => host == expected,
            Host::Under(parent) => host
                .strip_suffix(parent.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.')),
        };
        let port_matches = self
            .port
            .is_none_or(|port| url.port_or_known_default() == Some(port));
        scheme_matches && host_matches && port_matches
    }
}

/// Whether all of `text` matches `pattern`, as in `include_globs`. `*` is any run of characters
/// and `?` is any one byte, which is any one character of a URL.
pub(crate) fn matches_glob(pattern: &str, text: &str) -> bool {
    matches_wildcards(pattern, text, true)
}

/// Whether all of `text` matches `pattern`. Takes time in proportion to the two lengths
/// multiplied, at worst.
fn matches_wildcards(pattern: &str, text: &str, question_mark_is_any: bool) -> bool {
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut p, mut t) = (0, 0);
    // Where to go back to: after the last `*`, and the text it has not yet swallowed.
    let mut retry = None;
    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            p += 1;
            retry = Some((p, t));
        } else if pattern.get(p) == Some(&text[t]) ||
            question_mark_is_any && pattern.get(p) == Some(&b'?')
        {
            p += 1;
            t += 1;
        } else if let Some((after_star, swallowed)) = retry {
            p = after_star;
            t = swallowed + 1;
            retry = Some((p, t));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, url: &str) -> bool {
        let pattern: MatchPattern = pattern.parse().unwrap();
        pattern.matches(&Url::parse(url).unwrap())
    }

    #[test]
    fn matches_as_chrome_documents() {
        for (pattern, url, expected) in [
            ("https://*/*", "https://www.google.com/", true),
            ("https://*/*", "http://www.google.com/", false),
            ("https://*/foo*", "https://example.com/foo/bar.html", true),
            ("https://*/foo*", "https://example.com/bar", false),
            ("https://*.google.com/foo*bar", "https://docs.google.com/foobar", true),
            ("https://*.google.com/foo*bar", "https://google.com/foo/baz/bar", true),
            ("https://*.google.com/*", "https://notgoogle.com/", false),
            ("https://*.google.com/*", "https://google.com.evil.net/", false),
            ("file:///foo*", "file:///foo/bar.html", true),
            ("http://127.0.0.1/*", "http://127.0.0.1/foo", true),
            ("http://localhost/*", "http://localhost:8080/", true),
            ("http://localhost:1234/*", "http://localhost:8080/", false),
            ("*://mail.google.com/*", "https://mail.google.com/x", true),
            ("*://EXAMPLE.com/*", "https://example.com/x", true),
            ("*://*/*?q=1", "https://example.com/x?q=1", true),
            ("ws://*/*", "ws://example.com/x", true),
            ("ws://*/*", "http://example.com/x", false),
            ("<all_urls>", "https://example.com/", true),
            ("<all_urls>", "about:blank", false),
            ("<all_urls>", "data:text/html,x", false),
        ] {
            assert_eq!(matches(pattern, url), expected, "{pattern} on {url}");
        }
    }

    #[test]
    fn globs() {
        assert!(matches_glob("https://???.example.com/foo/*", "https://www.example.com/foo/bar"));
        assert!(!matches_glob("https://???.example.com/*", "https://my.example.com/"));
        assert!(matches_glob("*nytimes.com/???s/*", "https://www.nytimes.com/arts/x"));
        assert!(matches_glob("*a*b*c", "aaabbbabc"));
        assert!(!matches_glob("*a*b*c", "aaabbbab"));
    }

    #[test]
    fn rejects_bad_patterns() {
        for pattern in [
            "https://www.google.com",
            "https://*foo/bar",
            "https://foo.*.bar/baz",
            "http:/bar",
            "foo://*",
            "http://a:b/*",
            "",
        ] {
            assert!(pattern.parse::<MatchPattern>().is_err(), "{pattern}");
        }
    }
}
