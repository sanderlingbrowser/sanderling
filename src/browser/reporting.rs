//! Telling us about a problem. Nothing leaves the computer by itself: the menu shows what a report
//! says, and the person copies it, or sends it with their own mail program.

use std::path::Path;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sanderling::{NAME, crashes, downloads};

use super::Browser;
use super::bookmark_bar::Choice;
use crate::menu::Row;

const ADDRESS: &str = "problems@sanderlingbrowser.com";
/// Mail programs take only so much from another program.
const MOST_ERRORS: usize = 3;
const LONGEST_ERROR: usize = 300;
const PLAIN: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// What a report says about the browser, line by line.
fn details(version: &str, crashes: &str) -> Vec<String> {
    let mut lines = vec![
        format!("{NAME} {version}"),
        format!(
            "System: {} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    ];
    let errors: Vec<_> = crashes.lines().collect();
    if errors.is_empty() {
        lines.push("Errors: none".into());
    }
    let latest = errors.len().saturating_sub(MOST_ERRORS);
    for error in &errors[latest..] {
        let error: String = error.chars().take(LONGEST_ERROR).collect();
        lines.push(format!("Error: {error}"));
    }
    lines
}

/// The address that opens a mail with it.
fn mail(details: &[String], page: Option<&str>) -> String {
    let mut body = String::from("What happened?\r\n\r\n\r\nWhat did you expect?\r\n\r\n\r\n");
    if let Some(page) = page {
        body += &format!("Page: {page}\r\n");
    }
    body += &details.join("\r\n");
    let encode = |text| utf8_percent_encode(text, PLAIN);
    format!(
        "mailto:{ADDRESS}?subject={}&body={}",
        encode(&format!("Problem with {NAME}")),
        encode(&body)
    )
}

impl Browser {
    fn report_details(&self) -> Vec<String> {
        let read = |data: &Path| std::fs::read_to_string(data.join(crashes::FILE)).ok();
        let crashes = self.data.as_deref().and_then(read);
        // An installed copy knows which preview it is.
        let version = (self.shared.updates.as_ref()).map_or_else(
            || env!("CARGO_PKG_VERSION").to_owned(),
            |updates| updates.version().to_string(),
        );
        details(&version, &crashes.unwrap_or_default())
    }

    pub(super) fn report_rows(&self) -> Vec<Row<Choice>> {
        let mut rows = vec![
            Row::new("Only you can send this. It says:", None),
            Row::separator(),
        ];
        rows.extend((self.report_details().iter()).map(|line| Row::new(line, None)));
        let has_page = self.page_to_report().is_some();
        rows.extend([
            Row::separator(),
            Row::new("Write an email with it", Choice::WriteReport(false)),
            Row::new(
                "Write one that also names this page",
                has_page.then_some(Choice::WriteReport(true)),
            ),
            Row::new("Copy it", Choice::CopyReport),
            Row::separator(),
            Row::new(&format!("To {ADDRESS}"), None),
        ]);
        rows
    }

    /// Without what may be secret in the address.
    fn page_to_report(&self) -> Option<String> {
        let mut url = self.tabs.url()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Some(url.into())
    }

    pub(super) fn write_report(&self, names_page: bool) {
        let page = self.page_to_report().filter(|_| names_page);
        downloads::open_mail(&mail(&self.report_details(), page.as_deref()));
    }

    pub(super) fn copy_report(&self) {
        super::copy(&self.report_details().join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_errors() {
        let crashes = format!("first\nsecond\nthird\n{}\n", "é".repeat(1000));
        let lines = details("1", &crashes);
        assert_eq!(lines[2..4], ["Error: second", "Error: third"]);
        assert_eq!(lines[4].chars().count(), "Error: ".len() + LONGEST_ERROR);
        assert_eq!(details("1", "")[2], "Errors: none");
    }

    #[test]
    fn mails_have_nothing_but_the_details() {
        let details = ["a & b?".to_owned()];
        let mail = |page| mail(&details, page);
        assert!(mail(None).ends_with("expect%3F%0D%0A%0D%0A%0D%0Aa%20%26%20b%3F"));
        assert!(!mail(None).contains("Page"));
        assert!(
            mail(Some("https://a.test/b")).contains("Page%3A%20https%3A%2F%2Fa.test%2Fb%0D%0A")
        );
    }
}
