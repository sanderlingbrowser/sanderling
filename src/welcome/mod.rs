//! The page for somebody new, at `sanderling://welcome`: what to call them, one question about how they use the web,
//! and what Sanderling sets up for that. README.md says how to add to it.
//!
//! The page understands the answer by itself, with a small model, see `tools/welcome`. The browser
//! gets the words once, at the end, for the scene in the first tab, and forgets them, see
//! `browser/welcoming.rs`. Nothing writes them down. Only the name is kept.

use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "welcome";
pub const PAGE: &str = include_str!("page.html");

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://welcome/model.js \
    sanderling://welcome/scene.js sanderling://welcome/page.js; \
    style-src sanderling://welcome/page.css; font-src sanderling://welcome/newsreader.woff2; \
    img-src data:; connect-src sanderling://welcome; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The content of a file that the page asks for, and its type.
pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    const SCRIPT: &str = "text/javascript; charset=utf-8";
    Some(match path {
        "/page.css" => (include_bytes!("page.css"), "text/css; charset=utf-8"),
        "/page.js" => (include_bytes!("page.js"), SCRIPT),
        "/model.js" => (include_bytes!("model.js"), SCRIPT),
        "/scene.js" => (include_bytes!("scene.js"), SCRIPT),
        "/scene.frag" => (include_bytes!("scene.frag"), "text/plain; charset=utf-8"),
        "/newsreader.woff2" => (include_bytes!("newsreader.woff2"), "font/woff2"),
        _ => return None,
    })
}

pub fn address() -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/")).expect("is an address")
}

pub fn is_it(url: &Url) -> bool {
    url.scheme() == SCHEME && url.host_str() == Some(HOST)
}
