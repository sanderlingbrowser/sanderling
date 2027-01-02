//! How much memory each site uses: a page of the browser's own at `sanderling://memory`. What it
//! asks the browser is answered in `browser/memory_page.rs`. Nothing is measured unless it is open.

use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "memory";
pub const PAGE: &str = include_str!("page.html");

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://memory/page.js; \
    style-src sanderling://memory/page.css sanderling://memory/settings.css; img-src data:; \
    connect-src sanderling://memory; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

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

pub fn address() -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/")).expect("is an address")
}

/// Whether this is the page.
pub fn is_memory(url: &Url) -> bool {
    url.scheme() == SCHEME && url.host_str() == Some(HOST)
}
