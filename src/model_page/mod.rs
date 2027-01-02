//! A 3D model of what somebody has selected on a page, at `sanderling://model/` and its name. The
//! models are descriptions that `sanderling-models` checks and turns into triangles; the page only
//! draws them, in its own locked-in process. It cannot ask the browser anything else.

pub mod making;

use std::borrow::Cow;

use servo::WebViewId;
use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "model";
/// Whether anybody gets to see this. Without it there is no entry in the menu, and the page does not
/// open. Off until the release that is about 3D.
pub const IS_ON: bool = false;
/// Where the triangles of a model are, before its name.
const DATA: &str = "/data/";
/// Where the page asks how far a model is that is being made.
const STATE: &str = "/state/";

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://model/page.js; \
    style-src sanderling://model/page.css; font-src sanderling://model/gabarito.woff2; \
    img-src data:; connect-src sanderling://model/data/ sanderling://model/state/; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub const PAGE: &str = include_str!("page.html");

/// The content of a file that the page in this tab asks for, and its type.
pub fn file(path: &str, tab: Option<WebViewId>) -> Option<(Cow<'static, [u8]>, &'static str)> {
    let made = |start| path.strip_prefix(start)?.strip_prefix(making::PATH);
    if let Some(name) = made(STATE) {
        let state = making::state(name, tab)?.to_string();
        return Some((state.into_bytes().into(), "application/json"));
    }
    if let Some(name) = made(DATA) {
        let bytes = making::data(name, tab)?.to_vec();
        return Some((bytes.into(), "application/octet-stream"));
    }
    if let Some(id) = path.strip_prefix(DATA) {
        let model = sanderling_models::get(id)?;
        let built = sanderling_models::build(model.description);
        let built = built.inspect_err(|error| eprintln!("sanderling: {id}: {error}"));
        return Some((built.ok()?.to_bytes().into(), "application/octet-stream"));
    }
    let (content, mime): (&'static [u8], _) = match path {
        "/page.css" => (include_bytes!("page.css"), "text/css; charset=utf-8"),
        "/page.js" => (include_bytes!("page.js"), "text/javascript; charset=utf-8"),
        "/gabarito.woff2" => (include_bytes!("../whats_new/gabarito.woff2"), "font/woff2"),
        _ => return None,
    };
    Some((content.into(), mime))
}

/// The page with the model for the selected words, if there is one, and what it is called in the
/// menu. Looks only at the models that come with the browser, so nothing is sent anywhere.
pub fn for_selection(words: &str) -> Option<(Url, String)> {
    IS_ON.then(|| find(words))?
}

fn find(words: &str) -> Option<(Url, String)> {
    let model = sanderling_models::find(words)?;
    let url = Url::parse(&format!("{SCHEME}://{HOST}/{}", model.id)).expect("has a simple name");
    Some((url, format!("Show {} in 3D", model.label)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_right_model() {
        let (url, label) = find("The rocket engines ").unwrap();
        assert_eq!(url.as_str(), "sanderling://model/rocket-engine");
        assert_eq!(label, "Show rocket engine in 3D");
        assert_eq!(find("engine of growth"), None);
        assert_eq!(for_selection("rocket engine").is_some(), IS_ON);
        let (content, _) = file("/data/rocket-engine", None).unwrap();
        assert!(content.len() > 100_000);
        assert!(file("/data/../page.js", None).is_none() && file("/data/", None).is_none());
        assert!(file("/state/made/00", None).is_none() && file("/data/made/é", None).is_none());
    }
}
