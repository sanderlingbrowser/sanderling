//! Serves `chrome-extension://` addresses: the files of the extensions that are loaded.

use std::collections::HashMap;
use std::fs;
use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use base64::prelude::{BASE64_STANDARD, Engine};
use http::{HeaderName, HeaderValue, StatusCode};
use net::fetch::methods::fetch;
use net_traits::DiscardFetch;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{
    CredentialsMode, Destination, Origin, Referrer, RequestMode, ResponseTainting,
};
use percent_encoding::percent_decode_str;
use serde_json::json;
use servo::ServoUrl;
use servo::protocol_handler::{
    DoneChannel, FetchContext, NetworkError, ProtocolHandler, Request, ResourceFetchTiming,
    Response, ResponseBody,
};
use url::Url;

use super::downloads;
use super::manifest::{Extension, fill_in_messages, resolve};
use super::requests::Fetched;
use super::rules::Rules;
use crate::downloads::Downloads;

pub const SCHEME: &str = "chrome-extension";

/// Where an extension's pages reach sites through. See `api.js`.
const FETCH_PATH: &str = "_sanderling/fetch";
/// Where they save files through.
const DOWNLOAD_PATH: &str = "_sanderling/download";

const NO_FILE: &str = "the extension has no such file";

/// The extensions whose files are served, by id. Shared with Servo's network threads.
#[derive(Clone)]
pub struct Served {
    rules: Arc<Rules>,
    entries: Arc<RwLock<HashMap<String, Arc<Entry>>>>,
    downloads: Arc<OnceLock<Downloads>>,
}

struct Entry {
    extension: Arc<Extension>,
    /// Lets `api.js` run the scripts for `importScripts` in the background page.
    nonce: String,
}

impl Served {
    pub fn new(rules: Arc<Rules>) -> Self {
        Self {
            rules,
            entries: Arc::default(),
            downloads: Arc::default(),
        }
    }

    pub fn add(&self, extension: Arc<Extension>, nonce: String) {
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        entries.insert(extension.id.clone(), Arc::new(Entry { extension, nonce }));
    }

    pub fn set_downloads(&self, downloads: Downloads) {
        // There is one list for as long as the browser runs.
        let _ = self.downloads.set(downloads);
    }

    pub fn downloads(&self) -> Option<&Downloads> {
        self.downloads.get()
    }

    fn get(&self, id: &str) -> Option<Arc<Entry>> {
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        entries.get(id).cloned()
    }
}

impl ProtocolHandler for Served {
    fn load<'a>(
        &'a self,
        request: &'a mut Request,
        _: &mut DoneChannel,
        context: &FetchContext,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        let url = request.current_url();
        let Some(entry) = url.host_str().and_then(|id| self.get(id)) else {
            return Box::pin(ready(failure("this extension is not loaded")));
        };
        let path = percent_decode_str(url.path().trim_start_matches('/'))
            .decode_utf8_lossy()
            .into_owned();
        let is_own_page = is_from_extension(request, &entry.extension.id);

        if path == FETCH_PATH {
            let target = url
                .query()
                .and_then(|query| percent_decode_str(query).decode_utf8().ok())
                .and_then(|target| ServoUrl::parse(&target).ok())
                .filter(|target| entry.may_fetch(target));
            let (true, Some(target)) = (is_own_page, target) else {
                return Box::pin(ready(failure(
                    "the extension has no access to this address",
                )));
            };
            // The permission is for this name, wherever it leads.
            let local_network = self.rules.local_network.clone();
            local_network.allow(target.host_str().unwrap_or_default());
            let request = request_through(request, target);
            let mut context = context.clone();
            // The site can send it on to another one.
            context.may_follow = Some(Arc::new(move |url| {
                let may_follow = entry.may_fetch(url);
                if may_follow {
                    local_network.allow(url.host_str().unwrap_or_default());
                }
                may_follow
            }));
            return Box::pin(async move { fetch(request, &mut DiscardFetch, &context).await });
        }

        if path == DOWNLOAD_PATH {
            let options = percent_decode_str(url.query().unwrap_or_default()).decode_utf8_lossy();
            let (true, Some(downloads)) = (is_own_page, self.downloads.get()) else {
                return Box::pin(ready(failure("nothing can be saved from here")));
            };
            let (downloads, extension) = (downloads.clone(), entry.extension.clone());
            let (options, context) = (options.into_owned(), context.clone());
            let local_network = self.rules.local_network.clone();
            return Box::pin(async move {
                let sent = request.clone();
                let started = downloads::start(
                    downloads,
                    extension,
                    &options,
                    sent,
                    context,
                    &local_network,
                );
                let answer = match started.await {
                    Ok(id) => json!({ "value": id }),
                    Err(error) => json!({ "error": error }),
                };
                let timing = ResourceFetchTiming::new(request.timing_type());
                let response = Response::new(url, timing);
                *response.body.lock() = ResponseBody::Done(answer.to_string().into());
                response
            });
        }

        let is_own_page = is_own_page || is_from_sandboxed_page(request, &entry.extension.id);
        if !is_own_page && !entry.is_accessible(&path, request) {
            return Box::pin(ready(failure("web pages may not load this file")));
        }
        let is_document = request.destination == Destination::Document;
        if let Some((bytes, mime)) = entry.read(&path, is_document) {
            return Box::pin(ready(entry.respond(request, &path, bytes, &mime)));
        }
        // Service workers can make up files. Asking them only for what is not there keeps them from
        // slowing down the rest.
        let has_worker = (entry.extension.background.as_ref())
            .is_some_and(|background| background.worker.is_some());
        let is_worker =
            (request.target_webview_id).is_some_and(|webview| self.rules.is_background(webview));
        let may_ask = is_own_page || matches!(request.origin, Origin::Client);
        if !has_worker || is_worker || !may_ask {
            return Box::pin(ready(failure(NO_FILE)));
        }
        Box::pin(async move {
            let requests = &self.rules.web_requests;
            match requests.ask_worker(&entry.extension, request).await {
                Some(answer) => entry.pass_on(request, &path, answer),
                None => failure(NO_FILE),
            }
        })
    }

    /// The checks above take the place of the usual ones for other origins.
    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

impl Entry {
    fn may_fetch(&self, url: &ServoUrl) -> bool {
        matches!(url.scheme(), "http" | "https") && self.extension.has_access_to(url.as_url())
    }

    fn is_worker(&self, path: &str) -> bool {
        let background = self.extension.background.as_ref();
        background.is_some_and(|it| it.worker.is_some() && it.page == path)
    }

    fn background_html(&self, path: &str) -> Option<&str> {
        let background = self.extension.background.as_ref()?;
        (background.page == path).then_some(background.html.as_deref()?)
    }

    fn read(&self, path: &str, is_document: bool) -> Option<(Vec<u8>, String)> {
        // A service worker's page has the same address as its script.
        let is_page = is_document || !self.is_worker(path);
        if is_page && let Some(html) = self.background_html(path) {
            return Some((html.into(), "text/html; charset=utf-8".into()));
        }
        let bytes = fs::read(resolve(&self.extension.folder, path).ok()?).ok()?;
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        if mime == "text/css"
            && let Ok(css) = std::str::from_utf8(&bytes)
        {
            let css = fill_in_messages(css, &self.extension.messages);
            return Some((css.into(), "text/css; charset=utf-8".into()));
        }
        // An extension's text files are always UTF-8.
        let is_text = mime.type_() == "text" || mime.subtype() == "javascript";
        let charset = if is_text { "; charset=utf-8" } else { "" };
        Some((bytes, format!("{mime}{charset}")))
    }

    fn respond(&self, request: &Request, path: &str, bytes: Vec<u8>, mime: &str) -> Response {
        let url = request.current_url();
        let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        *response.body.lock() = ResponseBody::Done(bytes);
        let extension = &self.extension;
        let is_sandboxed =
            (extension.sandboxed_pages.iter()).any(|page| page.trim_start_matches('/') == path);
        let policy = if is_sandboxed {
            &extension.sandbox_policy
        } else {
            &extension.content_security_policy
        };
        let mut policy = with_own_address(policy, &extension.id);
        if self.background_html(path).is_some() {
            policy = with_nonce(&policy, &self.nonce);
        }
        for (name, value) in [
            (http::header::CONTENT_TYPE, mime),
            (http::header::CONTENT_SECURITY_POLICY, &policy),
        ] {
            if let Ok(value) = value.parse() {
                response.headers.insert(name, value);
            }
        }
        response
    }

    /// What a service worker answered.
    fn pass_on(&self, request: &Request, path: &str, answer: Fetched) -> Response {
        let Ok(body) = BASE64_STANDARD.decode(&answer.body) else {
            return failure(NO_FILE);
        };
        let mut response = self.respond(request, path, body, "text/plain; charset=utf-8");
        for (name, value) in &answer.headers {
            if let Ok(name) = HeaderName::try_from(name)
                && let Ok(value) = HeaderValue::try_from(value)
                // It cannot loosen the rules for the extension's pages.
                && name != http::header::CONTENT_SECURITY_POLICY
            {
                response.headers.insert(name, value);
            }
        }
        if let Ok(status) = StatusCode::try_from(answer.status) {
            response.status = status.into();
        }
        response
    }

    /// Whether the page that asks may have this file.
    fn is_accessible(&self, path: &str, request: &Request) -> bool {
        let asking = match &request.origin {
            // The browser itself, for a page that the user or an extension opens.
            Origin::Client => return matches!(request.mode, RequestMode::Navigate),
            Origin::Origin(origin) if origin.is_tuple() => {
                Url::parse(&format!("{}/", origin.ascii_serialization())).ok()
            }
            Origin::Origin(_) => None,
        };
        self.extension.accessible.iter().any(|files| {
            files.names.iter().any(|name| glob(name, path))
                && asking
                    .as_ref()
                    .is_some_and(|asking| files.matches.iter().any(|m| m.matches_site(asking)))
        })
    }
}

fn is_from_extension(request: &Request, id: &str) -> bool {
    match &request.origin {
        Origin::Origin(origin) => {
            origin.scheme() == Some(SCHEME)
                && origin.host().is_some_and(|host| host.to_string() == id)
        }
        Origin::Client => false,
    }
}

/// Whether a sandboxed page of the extension asks. Its origin is opaque, which leaves the address
/// it sends as its referrer. The engine sets that, and a page cannot name another origin's.
fn is_from_sandboxed_page(request: &Request, id: &str) -> bool {
    let (Referrer::Client(referrer) | Referrer::ReferrerUrl(referrer)) = &request.referrer else {
        return false;
    };
    request.origin.is_opaque() && referrer.scheme() == SCHEME && referrer.host_str() == Some(id)
}

/// The same request for a site's address, as if the site itself had made it. That way the
/// extension can read the answer.
fn request_through(request: &Request, target: ServoUrl) -> Request {
    let mut request = request.clone();
    request.origin = Origin::Origin(target.origin());
    request.url_list = vec![UrlWithBlobClaim::from_url_without_having_claimed_blob(
        target,
    )];
    request.mode = RequestMode::Navigate;
    // For the extension this is another site, so no cookies unless it asks for them.
    if request.credentials_mode == CredentialsMode::CredentialsSameOrigin {
        request.credentials_mode = CredentialsMode::Omit;
    }
    request.response_tainting = ResponseTainting::Basic;
    request
}

fn failure(reason: &str) -> Response {
    Response::network_error(NetworkError::ResourceLoadError(reason.into()))
}

/// Puts the extension's address in place of `'self'`, which the engine's policy checks only know
/// for the web.
fn with_own_address(policy: &str, id: &str) -> String {
    policy
        .split(' ')
        .map(|word| match word.strip_suffix(';') {
            _ if word.eq_ignore_ascii_case("'self'") => format!("{SCHEME}://{id}"),
            Some(word) if word.eq_ignore_ascii_case("'self'") => format!("{SCHEME}://{id};"),
            _ => word.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn with_nonce(policy: &str, nonce: &str) -> String {
    policy
        .split(';')
        .map(|directive| match directive.split_whitespace().next() {
            Some(name) if name.eq_ignore_ascii_case("script-src") => {
                format!("{directive} 'nonce-{nonce}'")
            }
            _ => directive.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Whether all of `text` matches `pattern`, where `*` is any run of characters.
fn glob(pattern: &str, text: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    text.strip_prefix(start).is_some_and(|text| {
        text.char_indices()
            .map(|(index, _)| index)
            .chain([text.len()])
            .any(|index| glob(rest, &text[index..]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob("*", ""));
        assert!(glob("img/*.png", "img/a/b.png"));
        assert!(!glob("img/*.png", "img/a.svg"));
        assert!(!glob("a.png", "b/a.png"));
    }

    #[test]
    fn own_address() {
        assert_eq!(
            with_own_address("script-src 'self'; style-src 'self' x", "abc"),
            "script-src chrome-extension://abc; style-src chrome-extension://abc x"
        );
    }

    #[test]
    fn nonces_go_to_scripts_only() {
        assert_eq!(
            with_nonce("default-src 'none'; script-src 'self'", "x"),
            "default-src 'none'; script-src 'self' 'nonce-x'"
        );
    }
}
