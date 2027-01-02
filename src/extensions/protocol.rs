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
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::json;
use servo::ServoUrl;
use servo::extension_clipboard::ClipboardAccess;
use servo::protocol_handler::{
    DoneChannel, FetchContext, NetworkError, ProtocolHandler, Request, ResourceFetchTiming,
    Response, ResponseBody,
};
use url::Url;

use super::downloads;
use super::files::Files;
use super::manifest::{CLIPBOARD_READ, Extension, fill_in_messages, resolve};
use super::moving;
use super::requests::Fetched;
use super::rules::Rules;
use crate::downloads::Downloads;

pub const SCHEME: &str = "chrome-extension";

/// Where an extension's pages reach sites through that it has permission for. See
/// `Rules::way_for_extension`.
const FETCH_PATH: &str = "_sanderling/fetch";
/// Where they save files through.
const DOWNLOAD_PATH: &str = "_sanderling/download";
/// And where they keep files for themselves.
const FILES_PATH: &str = "_sanderling/files";

/// The least that pages of newer extensions forbid, whatever their manifest says: scripts that are
/// not among the extension's files, and code from strings. Chrome does not install an extension that
/// allows itself more.
const LEAST_POLICY: &str = "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'";

const NO_FILE: &str = "the extension has no such file";

/// The extensions whose files are served, by id. Shared with Servo's network threads.
#[derive(Clone)]
pub struct Served {
    rules: Arc<Rules>,
    entries: Arc<RwLock<HashMap<String, Arc<Entry>>>>,
    downloads: Arc<OnceLock<Downloads>>,
    files: Files,
    /// The pages that write the data of extensions from other browsers, by id.
    moving: Arc<RwLock<HashMap<String, Arc<moving::Page>>>>,
}

struct Entry {
    extension: Arc<Extension>,
    /// Lets `api.js` run the scripts for `importScripts` in the background page.
    nonce: String,
}

impl Served {
    pub fn new(rules: Arc<Rules>, files: Files) -> Self {
        Self {
            rules,
            entries: Arc::default(),
            downloads: Arc::default(),
            files,
            moving: Arc::default(),
        }
    }

    pub fn add(&self, extension: Arc<Extension>, nonce: String) {
        let known = self.rules.extensions.write();
        let mut known = known.unwrap_or_else(PoisonError::into_inner);
        known.insert(extension.id.clone(), extension.clone());
        drop(known);
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        entries.insert(extension.id.clone(), Arc::new(Entry { extension, nonce }));
    }

    pub fn remove(&self, id: &str) {
        let known = self.rules.extensions.write();
        known.unwrap_or_else(PoisonError::into_inner).remove(id);
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        entries.remove(id);
        drop(entries);
        self.files.forget(id);
    }

    pub(super) fn files(&self) -> Files {
        self.files.clone()
    }

    /// What an extension may do with the clipboard at any time.
    pub fn clipboard_access(&self, id: &str) -> ClipboardAccess {
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        let has = |name| (entries.get(id)).is_some_and(|entry| entry.extension.has_permission(name));
        ClipboardAccess {
            can_read: has(CLIPBOARD_READ),
            can_write: has("clipboardWrite"),
        }
    }

    pub(super) fn set_moving(&self, id: &str, page: Option<Arc<moving::Page>>) {
        let mut moving = self.moving.write().unwrap_or_else(PoisonError::into_inner);
        match page {
            Some(page) => moving.insert(id.to_owned(), page),
            None => moving.remove(id),
        };
    }

    /// An extension that is being moved here has nothing but the page for that.
    fn for_move(&self, request: &Request, url: &ServoUrl) -> Option<Response> {
        let id = url.host_str()?;
        let moving = self.moving.read().unwrap_or_else(PoisonError::into_inner);
        let page = moving.get(id)?.clone();
        drop(moving);
        let name = url.path().strip_prefix('/')?.strip_prefix(moving::PATH)?;
        let is_allowed = is_from_extension(request, id)
            || matches!(request.origin, Origin::Client) && name == "page.html";
        let query = percent_decode_str(url.query().unwrap_or_default()).decode_utf8_lossy();
        let (bytes, mime) = is_allowed.then(|| page.read(name, &query)).flatten()?;
        let mut response =
            Response::new(url.clone(), ResourceFetchTiming::new(request.timing_type()));
        *response.body.lock() = ResponseBody::Done(bytes);
        let policy = format!("default-src {SCHEME}://{id}");
        for (name, value) in [
            (http::header::CONTENT_TYPE, mime),
            (http::header::CONTENT_SECURITY_POLICY, &policy),
        ] {
            if let Ok(value) = value.parse() {
                response.headers.insert(name, value);
            }
        }
        Some(response)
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
        if let Some(response) = self.for_move(request, &url) {
            return Box::pin(ready(response));
        }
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
                .filter(|target| may_fetch(&entry.extension, target));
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
                let may_follow = may_fetch(&entry.extension, url);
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

        if path == FILES_PATH {
            if !is_own_page {
                return Box::pin(ready(failure("web pages may not use these files")));
            }
            let wish = percent_decode_str(url.query().unwrap_or_default()).decode_utf8_lossy();
            let wish = wish.into_owned();
            return Box::pin(async move {
                self.files.answer(&entry.extension.id, wish, request, url).await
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

impl ProtocolHandler for Files {
    fn load<'a>(
        &'a self,
        request: &'a mut Request,
        _: &mut DoneChannel,
        _: &FetchContext,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        let url = request.current_url();
        Box::pin(async move {
            let response = self.serve(request, url).await;
            response.unwrap_or_else(|| failure("there is no such file for this page"))
        })
    }

    /// Only the extension itself has them.
    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

impl Entry {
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
        if !is_sandboxed {
            policy = with_workers(&policy, &extension.id);
        }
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
        // In addition to the extension's own policy. What one of them forbids is forbidden.
        if extension.manifest_version > 2 && !is_sandboxed {
            let least = with_own_address(LEAST_POLICY, &extension.id);
            let mut least = with_workers(&least, &extension.id);
            if self.background_html(path).is_some() {
                least = with_nonce(&least, &self.nonce);
            }
            match least.parse() {
                Ok(least) => response.headers.append(http::header::CONTENT_SECURITY_POLICY, least),
                Err(_) => return failure(NO_FILE),
            };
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
            // The browser itself. A top-level navigation is the user or an extension opening the
            // page, so any of the extension's files may load. A navigation of a nested frame
            // (an iframe, or a form or link that targets one), though, is a page embedding the
            // file, so `web_accessible_resources` decides, keyed on the embedding document. Its
            // origin is the client's origin, which the gateway stamps from the browser's own view
            // of the process, so a page cannot forge it.
            Origin::Client => {
                if matches!(request.mode, RequestMode::Navigate) && !is_nested(request) {
                    return true;
                }
                match request.client.as_ref().map(|client| &client.origin) {
                    // The extension embedding one of its own files in a nested frame.
                    Some(Origin::Origin(origin))
                        if origin.scheme() == Some(SCHEME) &&
                            origin
                                .host()
                                .is_some_and(|host| host.to_string() == self.extension.id) =>
                    {
                        return true;
                    }
                    Some(Origin::Origin(origin)) if origin.is_tuple() => {
                        Url::parse(&format!("{}/", origin.ascii_serialization())).ok()
                    }
                    _ => None,
                }
            }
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

/// Whether the request navigates a nested browsing context (an iframe or other subframe) rather
/// than a top-level page. The gateway stamps this from the browser's own view of the process, so a
/// compromised renderer cannot claim a nested navigation is top-level.
fn is_nested(request: &Request) -> bool {
    request
        .client
        .as_ref()
        .is_some_and(|client| client.is_nested_browsing_context)
}

pub(super) fn is_from_extension(request: &Request, id: &str) -> bool {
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

/// Whether an extension's pages can read what this address answers.
pub(super) fn may_fetch(extension: &Extension, url: &ServoUrl) -> bool {
    matches!(url.scheme(), "http" | "https") && extension.has_access_to(url.as_url())
}

/// The address of the extension's own through which its pages reach this one.
pub(super) fn way_through(id: &str, url: &ServoUrl) -> ServoUrl {
    let target = utf8_percent_encode(url.as_str(), NON_ALPHANUMERIC);
    ServoUrl::parse(&format!("{SCHEME}://{id}/{FETCH_PATH}?{target}")).expect("it is an address")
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

fn sources_of<'a>(policy: &'a str, wanted: &str) -> Option<&'a str> {
    policy.split(';').find_map(|directive| {
        let (name, sources) = directive.trim().split_once(char::is_whitespace)?;
        name.eq_ignore_ascii_case(wanted).then_some(sources)
    })
}

/// Pages that may run the extension's own scripts may also start workers from blobs, as in Chrome.
/// WPS PDF reads files in one. Those get the page's policy, which keeps other scripts out of them.
fn with_workers(policy: &str, id: &str) -> String {
    let sources_of = |wanted| sources_of(policy, wanted);
    let own = format!("{SCHEME}://{id}");
    match sources_of("script-src").or_else(|| sources_of("default-src")) {
        Some(sources)
            if sources_of("worker-src").is_none()
                && sources_of("child-src").is_none()
                && sources.split_whitespace().any(|source| source == own) =>
        {
            format!("{policy}; worker-src {sources} blob:")
        }
        _ => policy.to_owned(),
    }
}

fn with_nonce(policy: &str, nonce: &str) -> String {
    let sources_of = |wanted| sources_of(policy, wanted);
    // Without rules of their own, scripts follow those for everything.
    if sources_of("script-src").is_none()
        && let Some(sources) = sources_of("default-src")
    {
        return format!("{policy}; script-src {sources} 'nonce-{nonce}'");
    }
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
    fn web_pages_may_only_frame_web_accessible_files() {
        use std::path::Path;

        use net_traits::request::{InsecureRequestsPolicy, RequestBuilder, RequestClient};

        // The fixture lists `accessible/*` as web-accessible to `http://127.0.0.1/*` only.
        let extension = Arc::new(Extension::load(Path::new("tests/extension"), "en").unwrap());
        let own_id = extension.id.clone();
        let entry = Entry {
            extension,
            nonce: String::new(),
        };

        let url = UrlWithBlobClaim::from_url_without_having_claimed_blob(
            ServoUrl::parse(&format!("chrome-extension://{own_id}/x")).unwrap(),
        );
        // A navigation request, as the engine builds one: its own origin is the browser (Client),
        // and the embedding document (if any) is named by the client, with the browser's own view
        // of whether it is a nested frame.
        let navigation = |embedder: Option<&str>, nested: bool| {
            let client = embedder.map(|origin| RequestClient {
                preloaded_resources: Default::default(),
                policy_container: Default::default(),
                origin: Origin::Origin(ServoUrl::parse(origin).unwrap().origin()),
                is_nested_browsing_context: nested,
                insecure_requests_policy: InsecureRequestsPolicy::DoNotUpgrade,
                upgrade_insecure_navigations_set: Default::default(),
                has_trustworthy_ancestor_origin: false,
                network_partition_key: None,
                frame_place: None,
            });
            let mut builder = RequestBuilder::new(None, url.clone(), Referrer::NoReferrer)
                .mode(RequestMode::Navigate)
                .destination(Destination::Document);
            if let Some(client) = client {
                builder = builder.client(client);
            }
            builder.build()
        };
        let accessible = |path: &str, request| entry.is_accessible(path, &request);

        // A top-level navigation opens any file: the user or the extension going to the page.
        assert!(accessible("page.html", navigation(None, false)));
        assert!(accessible("page.html", navigation(Some("http://127.0.0.1/"), false)));

        // Framing a web-accessible file is allowed, but only from a site it is accessible to.
        assert!(accessible(
            "accessible/file.txt",
            navigation(Some("http://127.0.0.1/"), true)
        ));
        assert!(!accessible(
            "accessible/file.txt",
            navigation(Some("http://evil.example/"), true)
        ));

        // A page may not frame a file that is not web-accessible, however it aims the navigation.
        assert!(!accessible("page.html", navigation(Some("http://127.0.0.1/"), true)));
        assert!(!accessible(
            "manifest.json",
            navigation(Some("http://127.0.0.1/"), true)
        ));

        // The extension may still frame its own files.
        let own = format!("chrome-extension://{own_id}/");
        assert!(accessible("page.html", navigation(Some(&own), true)));
    }

    #[test]
    fn own_address() {
        assert_eq!(
            with_own_address("script-src 'self'; style-src 'self' x", "abc"),
            "script-src chrome-extension://abc; style-src chrome-extension://abc x"
        );
    }

    #[test]
    fn workers_can_come_from_blobs() {
        let own = "script-src chrome-extension://abc x";
        assert_eq!(
            with_workers(own, "abc"),
            format!("{own}; worker-src chrome-extension://abc x blob:")
        );
        for policy in [
            "script-src https://a.example",
            "script-src chrome-extension://abc; worker-src chrome-extension://abc",
            "default-src 'none'",
        ] {
            assert_eq!(with_workers(policy, "abc"), policy);
        }
    }

    #[test]
    fn nonces_go_to_scripts_only() {
        assert_eq!(
            with_nonce("default-src 'none'; script-src 'self'", "x"),
            "default-src 'none'; script-src 'self' 'nonce-x'"
        );
        // As in Hola VPN.
        assert_eq!(
            with_nonce("img-src *; default-src 'self'", "x"),
            "img-src *; default-src 'self'; script-src 'self' 'nonce-x'"
        );
        assert_eq!(with_nonce("img-src *", "x"), "img-src *");
    }
}
