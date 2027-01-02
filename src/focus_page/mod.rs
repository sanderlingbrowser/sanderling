//! Where the user says what they work on, at `sanderling://focus`. It is answered in
//! `browser/focusing.rs`. See `crate::focus` for what the mode does.

use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "focus";
pub const PAGE: &str = include_str!("page.html");

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://focus/page.js; \
    style-src sanderling://focus/page.css sanderling://focus/settings.css; img-src data:; \
    connect-src sanderling://focus; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    const CSS: &str = "text/css; charset=utf-8";
    Some(match path {
        "/page.css" => (include_bytes!("page.css"), CSS),
        "/settings.css" => (include_bytes!("../settings_page/page.css"), CSS),
        "/page.js" => (include_bytes!("page.js"), "text/javascript; charset=utf-8"),
        _ => return None,
    })
}

pub fn address() -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/")).expect("is an address")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_limits() {
        let most = crate::focus::LONGEST_TASK;
        assert!(PAGE.contains(&format!("maxlength=\"{most}\"")));
    }
}
