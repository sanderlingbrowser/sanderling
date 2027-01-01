//! Telling us about a problem: a page of the browser's own at `sanderling://report`. It shows all
//! that a report says, and nothing leaves the computer before the user presses a button there. What
//! it asks the browser is answered in `browser/reporting.rs`.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sanderling::{NAME, crashes};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "report";
pub const PAGE: &str = include_str!("page.html");

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://report/page.js; \
    style-src sanderling://report/page.css sanderling://report/settings.css; img-src data:; \
    connect-src sanderling://report; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Takes reports that are sent with one click, see reports/README.md. Without such a place, the page
/// would only offer an email and a copy.
const COLLECTOR: Option<&str> = Some("https://reports.sanderlingbrowser.com/v1/report");
pub const MAIL: &str = "problems@sanderlingbrowser.com";

const MOST_ERRORS: usize = 3;
const LONGEST_ERROR: usize = 300;
/// In letters, of what the user writes and of the address. The page has the same limits.
const LONGEST_TEXT: usize = 4000;
const LONGEST_ADDRESS: usize = 1000;
/// Mail programs take only so much from another program.
const LONGEST_IN_MAIL: usize = 1200;
const PLAIN: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The content of a file that the page asks for, and its type.
pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    const CSS: &str = "text/css; charset=utf-8";
    Some(match path {
        "/page.css" => (include_bytes!("page.css"), CSS),
        "/settings.css" => (include_bytes!("../settings_page/page.css"), CSS),
        "/page.js" => (include_bytes!("page.js"), "text/javascript; charset=utf-8"),
        _ => return None,
    })
}

/// The page, for the problem that the browser keeps under this number. Without one that it knows,
/// such as after a restart, the page starts empty.
pub fn address(number: u64) -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/?problem={number}")).expect("is an address")
}

/// Where a report goes with one click.
pub fn collector() -> Option<Url> {
    #[cfg(feature = "test-updates")]
    if let Ok(address) = std::env::var("SANDERLING_TEST_REPORTS") {
        return Some(Url::parse(&address).expect("SANDERLING_TEST_REPORTS is not an address"));
    }
    COLLECTOR.map(|address| Url::parse(address).expect("the address is right"))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Site,
    Crash,
    Other,
}

/// What the user was looking at when they wanted to report something.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Problem {
    pub kind: Kind,
    /// See [`address_to_report`].
    pub page: Option<String>,
    /// Whether ads were blocked there.
    pub ad_blocking: Option<bool>,
}

/// All that is ever sent. The page shows each of these, and leaves out what the user does not want
/// to send.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    kind: Kind,
    text: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ad_blocking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
}

impl Report {
    /// The page keeps to the limits itself, so a report beyond them is a mistake, and nothing is cut
    /// off without the user seeing it.
    pub fn is_right(&self) -> bool {
        let fits = |text: &str, longest| text.chars().count() <= longest;
        fits(&self.text, LONGEST_TEXT)
            && fits(self.page.as_deref().unwrap_or_default(), LONGEST_ADDRESS)
            && self.errors.len() <= MOST_ERRORS
    }

    /// The address that opens a mail with it. None if it is too long for that.
    pub fn mail(&self) -> Option<Url> {
        let text = match self.text.trim() {
            "" => "What happened?\n\n\nWhat did you expect?\n\n",
            text if text.chars().count() > LONGEST_IN_MAIL => return None,
            text => text,
        };
        let mut lines = vec![text, ""];
        let page = self.page.as_ref().map(|page| format!("Page: {page}"));
        lines.extend(page.as_deref());
        let ads = match self.ad_blocking {
            Some(true) => Some("Ad blocking: on"),
            Some(false) => Some("Ad blocking: off"),
            None => None,
        };
        lines.extend(ads);
        let version = format!("{NAME} {}", self.version);
        lines.push(&version);
        let system = self.system.as_ref().map(|system| format!("System: {system}"));
        lines.extend(system.as_deref());
        let errors: Vec<_> = (self.errors.iter()).map(|error| format!("Error: {error}")).collect();
        lines.extend(errors.iter().map(String::as_str));

        let subject = match self.kind {
            Kind::Site => "A site does not work",
            Kind::Crash => "A crash",
            Kind::Other => "A problem",
        };
        let encode = |text: &str| utf8_percent_encode(text, PLAIN).to_string();
        let body = lines.join("\n").replace('\n', "\r\n");
        let subject = encode(&format!("{subject} in {NAME}"));
        Url::parse(&format!("mailto:{MAIL}?subject={subject}&body={}", encode(&body))).ok()
    }
}

/// Without what may be secret in an address. None for what is not on the web.
pub fn address_to_report(url: &Url) -> Option<String> {
    let mut url = url.clone();
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url.to_string()).filter(|url| url.len() <= LONGEST_ADDRESS)
}

/// The latest lines of the file about crashes, the newest first.
pub fn latest_errors(crashes: &str) -> Vec<String> {
    let lines = crashes.lines().rev().filter(|line| !line.is_empty());
    let cut = |line| crashes::readable(line).chars().take(LONGEST_ERROR).collect();
    lines.take(MOST_ERRORS).map(cut).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            kind: Kind::Site,
            text: "a & b?\nc".into(),
            version: "1".into(),
            page: None,
            ad_blocking: None,
            system: None,
            errors: Vec::new(),
        }
    }

    #[test]
    fn only_the_latest_errors() {
        let crashes = format!("first\nsecond\nthird\n{}\n", "é".repeat(1000));
        let errors = latest_errors(&crashes);
        assert_eq!(errors[1..], ["third", "second"]);
        assert_eq!(errors[0].chars().count(), LONGEST_ERROR);
        assert!(latest_errors("").is_empty());
    }

    #[test]
    fn addresses_without_secrets() {
        let report = |url| address_to_report(&Url::parse(url).unwrap());
        let address = report("https://me:secret@a.test/b?token=1#c");
        assert_eq!(address.as_deref(), Some("https://a.test/b"));
        for other in ["file:///home/me/a.html", "data:,a", "sanderling://settings/", "about:blank"] {
            assert_eq!(report(other), None);
        }
    }

    #[test]
    fn says_nothing_that_was_left_out() {
        let text = serde_json::to_string(&report()).unwrap();
        assert_eq!(text, r#"{"kind":"site","text":"a & b?\nc","version":"1"}"#);
        let mail = report().mail().unwrap();
        let body = "body=a%20%26%20b%3F%0D%0Ac%0D%0A%0D%0ASanderling%201";
        assert!(mail.as_str().ends_with(body), "{mail}");
        let all = Report {
            page: Some("https://a.test/b".into()),
            ad_blocking: Some(true),
            system: Some("Linux".into()),
            errors: vec!["at a.rs".into()],
            ..report()
        };
        let mail = all.mail().unwrap();
        for part in ["Page%3A%20https%3A%2F%2Fa.test%2Fb", "blocking%3A%20on", "System%3A%20Linux", "Error%3A%20at%20a.rs"] {
            assert!(mail.as_str().contains(part), "{part}");
        }
    }

    #[test]
    fn limits() {
        let text = |length| Report { text: "é".repeat(length), ..report() };
        assert!(text(LONGEST_TEXT).is_right() && !text(LONGEST_TEXT + 1).is_right());
        assert!(text(LONGEST_IN_MAIL).mail().is_some() && text(LONGEST_IN_MAIL + 1).mail().is_none());
        // Not silently, if the page and the browser ever differ.
        let more = r#"{"kind":"site","text":"","version":"1","cookies":"a"}"#;
        assert!(serde_json::from_str::<Report>(more).is_err());
        let script = include_str!("page.js");
        assert!(script.contains(&format!("LONGEST_TEXT = {LONGEST_TEXT};")));
        assert!(script.contains(&format!("LONGEST_ADDRESS = {LONGEST_ADDRESS};")));
        assert!(script.contains(&format!("LONGEST_IN_MAIL = {LONGEST_IN_MAIL};")));
    }
}
