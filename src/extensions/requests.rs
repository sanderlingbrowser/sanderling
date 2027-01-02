//! `chrome.webRequest`: tells extensions about requests, and lets those with the permission
//! `webRequestBlocking` stop or change them.
//!
//! The network's threads check the listeners' filters, so a request that nobody listens for costs
//! next to nothing. What passes goes to the extension's page by way of the main thread, which
//! takes all that has come in at once. Only the request itself waits for the answer.

use std::collections::BTreeSet;
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use http::header::{HeaderMap, HeaderName, HeaderValue, PROXY_AUTHENTICATE, WWW_AUTHENTICATE};
use net::request_filter::{
    Action, BLOCKED, Moment, Reply, Sender, Stage, Wait, reply_channel, set_watched_stages,
};
use net_traits::NetworkError;
use net_traits::request::{Origin, Request, RequestMode};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use servo::user_contents::MatchPattern;
use servo::{EventLoopWaker, ServoUrl, WebViewId, WorldDocumentId};
use tokio::time::timeout;
use url::Url;

use super::manifest::{Extension, parse_patterns};
use super::protocol::SCHEME;
use super::rules::{RESOURCE_TYPES, resource_type};
use super::session::{document_id, frame_id, milliseconds};

/// What the names of the events begin with. After the name come a space and the listener's filter
/// and options as JSON, so that listeners which want different things are different events.
pub const PREFIX: &str = "webRequest.";

/// Shared with the network's threads.
#[derive(Default)]
pub struct WebRequests {
    /// Replaced as a whole.
    listeners: RwLock<Arc<Vec<Listener>>>,
    events: Mutex<Vec<Event>>,
    waker: Mutex<Option<Arc<dyn EventLoopWaker>>>,
    watches_responses: AtomicBool,
}

/// The name of a service worker's `fetch` event.
pub const FETCH: &str = "_worker.fetch";
const FETCH_LIMIT: Duration = Duration::from_secs(30);

/// A service worker's answer to its `fetch` event.
#[derive(Deserialize)]
pub struct Fetched {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// In base64.
    pub body: String,
}

/// For the main thread to pass on.
pub struct Event {
    pub extension_id: String,
    pub name: String,
    pub webview: Option<WebViewId>,
    pub document: Option<WorldDocumentId>,
    /// The only tab that the listener wants to know about.
    pub wanted_tab: Option<i64>,
    /// JSON without the last brace, for the tab to be added.
    pub details: String,
    /// None if the request does not wait.
    pub answer: Option<Answer>,
}

/// Takes what the listener returned, as [`Decision`] in JSON.
pub type Answer = Sender<String>;

struct Listener {
    extension: Arc<Extension>,
    name: String,
    stage: Stage,
    /// None for all.
    urls: Option<Vec<MatchPattern>>,
    /// Bits for `RESOURCE_TYPES`.
    types: u16,
    tab: Option<i64>,
    wants_headers: bool,
    is_blocking: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    #[serde(default)]
    urls: Vec<String>,
    types: Option<Vec<String>>,
    tab_id: Option<i64>,
}

/// `BlockingResponse`.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Decision {
    cancel: Option<bool>,
    redirect_url: Option<String>,
    request_headers: Option<Vec<Header>>,
    response_headers: Option<Vec<Header>>,
    auth_credentials: Option<Credentials>,
}

/// `AuthCredentials`.
#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    name: String,
    value: Option<String>,
    binary_value: Option<Vec<u8>>,
}

#[derive(Default, Deserialize)]
struct Returned {
    value: Option<Decision>,
}

/// Fails if the extension may not listen like this.
pub fn check(extension: &Arc<Extension>, name: &str) -> Result<(), String> {
    Listener::new(extension, name).map(|_| ())
}

impl Listener {
    fn new(extension: &Arc<Extension>, name: &str) -> Result<Self, String> {
        if !extension.has_permission("webRequest") {
            return Err("The extension does not have the webRequest permission.".into());
        }
        let (event, details) = name.split_once(' ').ok_or("There is no filter.")?;
        let stage = match event.strip_prefix(PREFIX) {
            Some("onBeforeRequest") => Stage::BeforeRequest,
            Some("onBeforeSendHeaders") => Stage::BeforeSendHeaders,
            Some("onSendHeaders") => Stage::SendHeaders,
            Some("onHeadersReceived") => Stage::HeadersReceived,
            Some("onAuthRequired") => Stage::AuthRequired,
            Some("onBeforeRedirect") => Stage::BeforeRedirect,
            Some("onResponseStarted") => Stage::ResponseStarted,
            Some("onCompleted") => Stage::Completed,
            Some("onErrorOccurred") => Stage::ErrorOccurred,
            _ => return Err(format!("Sanderling does not support {event} yet.")),
        };
        let (filter, options): (Filter, Vec<String>) =
            serde_json::from_str(details).map_err(|error| format!("Invalid filter: {error}"))?;
        let has = |option| options.iter().any(|name| name == option);
        // In place of `blocking`, a listener that answers later.
        let is_later = stage == Stage::AuthRequired && has("asyncBlocking");
        let is_blocking = has("blocking") || is_later;
        let may_answer = extension.has_permission("webRequestBlocking")
            || stage == Stage::AuthRequired && extension.has_permission("webRequestAuthProvider");
        if is_blocking && !may_answer {
            return Err("You do not have permission to use blocking webRequest listeners.".into());
        }
        // Patterns only know the web. A WebSocket's address is checked as if it were for a page.
        let urls: Vec<_> = filter
            .urls
            .iter()
            .map(|url| match url.strip_prefix("ws") {
                Some(rest) if rest.starts_with("://") || rest.starts_with("s://") => {
                    format!("http{rest}")
                }
                _ => url.clone(),
            })
            .collect();
        let types = match &filter.types {
            None => u16::MAX,
            Some(types) => RESOURCE_TYPES
                .iter()
                .enumerate()
                .filter(|(_, name)| types.iter().any(|wanted| wanted == *name))
                .fold(0, |bits, (index, _)| bits | 1 << index),
        };
        Ok(Self {
            extension: extension.clone(),
            name: name.to_owned(),
            stage,
            // Some patterns are only for files of extensions, which leaves none. That is not all.
            urls: (!urls.is_empty())
                .then(|| parse_patterns(&urls))
                .transpose()
                .map_err(|error| error.to_string())?,
            types,
            tab: filter.tab_id,
            wants_headers: has("requestHeaders") || has("responseHeaders"),
            is_blocking: is_blocking
                && matches!(
                    stage,
                    Stage::BeforeRequest
                        | Stage::BeforeSendHeaders
                        | Stage::HeadersReceived
                        | Stage::AuthRequired
                ),
        })
    }

    fn wants(&self, stage: Stage, kind: u16, url: &Url, initiator: Option<&Url>) -> bool {
        self.stage == stage
            && self.types & kind != 0
            && (self.urls.as_ref())
                .is_none_or(|urls| urls.iter().any(|pattern| pattern.matches(url)))
            && self.extension.has_access_to(url)
            // A page's address needs no permission for the page that links to it.
            && (kind == 1 || initiator.is_none_or(|url| self.extension.has_access_to(url)))
    }
}

impl WebRequests {
    /// Called on the main thread when there are events to take.
    pub fn set_waker(&self, waker: Arc<dyn EventLoopWaker>) {
        *lock(&self.waker) = Some(waker);
    }

    /// `names` are the events that the extension listens for.
    pub fn set_listeners(&self, extension: &Arc<Extension>, names: &BTreeSet<String>) {
        let mut listeners = self
            .listeners
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let others = mem::take(&mut *listeners);
        // Requests that are being checked have the old ones.
        let mut new: Vec<_> = Vec::new();
        for listener in others.iter() {
            if listener.extension.id != extension.id {
                new.extend(Listener::new(&listener.extension, &listener.name));
            }
        }
        new.extend(
            names
                .iter()
                .filter_map(|name| Listener::new(extension, name).ok()),
        );
        *listeners = Arc::new(new);
        self.watch_stages(&listeners);
    }

    /// Whether there are rules that ask about responses, which are looked at in the same place.
    pub fn set_watches_responses(&self, watches: bool) {
        if self.watches_responses.swap(watches, Ordering::Relaxed) != watches {
            self.watch_stages(
                &self
                    .listeners
                    .read()
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }

    fn watch_stages(&self, listeners: &[Listener]) {
        let for_rules = self.watches_responses.load(Ordering::Relaxed);
        let for_rules = for_rules.then_some(Stage::HeadersReceived);
        set_watched_stages(listeners.iter().map(|it| it.stage).chain(for_rules));
    }

    pub fn take_events(&self) -> Vec<Event> {
        mem::take(&mut *lock(&self.events))
    }

    fn send(&self, events: Vec<Event>) {
        let was_empty = {
            let mut queue = lock(&self.events);
            let was_empty = queue.is_empty();
            queue.extend(events);
            was_empty
        };
        if was_empty && let Some(waker) = &*lock(&self.waker) {
            waker.wake();
        }
    }

    /// Asks an extension's service worker for something that is not among its files, on behalf of
    /// one of its pages. None if it does not have it either.
    pub async fn ask_worker(&self, extension: &Extension, request: &Request) -> Option<Fetched> {
        #[derive(Deserialize)]
        struct Returned {
            value: Fetched,
        }
        let mut details = json!({
            "url": request.current_url().as_str(),
            "method": request.method.as_str(),
            "headers": headers_json(&request.headers, true),
            "destination": request.destination.as_str(),
            "isNavigation": matches!(request.mode, RequestMode::Navigate),
        })
        .to_string();
        details.pop();
        let (sender, receiver) = reply_channel();
        self.send(vec![Event {
            extension_id: extension.id.clone(),
            name: FETCH.into(),
            webview: request.target_webview_id,
            document: request.pipeline_id.map(WorldDocumentId),
            wanted_tab: None,
            details,
            answer: Some(sender),
        }]);
        let answer = timeout(FETCH_LIMIT, receiver).await.ok()?.ok()?;
        let returned: Returned = serde_json::from_str(&answer).ok()?;
        Some(returned.value)
    }

    /// Called on the network's threads.
    pub fn watch(&self, moment: Moment) -> Option<Wait> {
        let request = moment.request;
        // Chrome hides those as well: they say what is installed, and nobody may hold them back.
        if request.is_browsers_own {
            return None;
        }
        let url = request.current_url();
        let url = web_address(url.as_url())?;
        let initiator = match &request.origin {
            Origin::Origin(origin) if origin.is_tuple() => {
                Url::parse(&origin.ascii_serialization()).ok()
            }
            _ => None,
        };
        // An extension's page that waits for its own request cannot answer.
        let is_stuck = |extension: &Extension| {
            request.synchronous
                && initiator.as_ref().is_some_and(|url| {
                    url.scheme() == SCHEME && url.host_str() == Some(&extension.id)
                })
        };
        let listeners = self
            .listeners
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let index = resource_type(request);
        let site = initiator
            .as_ref()
            .filter(|url| matches!(url.scheme(), "http" | "https"));
        let mut base = None;
        let mut waiting = Vec::new();
        let mut events = Vec::new();
        for listener in listeners.iter() {
            if !listener.wants(moment.stage, 1 << index, &url, site)
                || is_stuck(&listener.extension)
            {
                continue;
            }
            let base = base.get_or_insert_with(|| describe(&moment, index, initiator.as_ref()));
            let mut details = json!(base).to_string();
            details.pop();
            if listener.wants_headers
                && let Some(headers) = moment.headers
            {
                let is_request =
                    matches!(moment.stage, Stage::BeforeSendHeaders | Stage::SendHeaders);
                let key = if is_request {
                    "requestHeaders"
                } else {
                    "responseHeaders"
                };
                details += &format!(r#","{key}":{}"#, headers_json(headers, is_request));
            }
            let answer = listener.is_blocking.then(|| {
                let (sender, receiver) = reply_channel();
                waiting.push((listener.extension.clone(), receiver));
                sender
            });
            events.push(Event {
                extension_id: listener.extension.id.clone(),
                name: listener.name.clone(),
                webview: request.target_webview_id,
                document: request.pipeline_id.map(WorldDocumentId),
                wanted_tab: listener.tab,
                details,
                answer,
            });
        }
        if events.is_empty() {
            return None;
        }
        self.send(events);
        if waiting.is_empty() {
            return None;
        }
        let stage = moment.stage;
        let is_document = index < 2;
        let headers = moment.headers.cloned().unwrap_or_default();
        Some(Box::pin(async move {
            let mut decisions = Vec::new();
            for (extension, receiver) in waiting {
                // It fails if the listener is gone or has nothing to say.
                let Ok(answer) = receiver.await else {
                    continue;
                };
                // The permission can be gone by now.
                if !extension.may_call("webRequest") {
                    continue;
                }
                if let Ok(Returned {
                    value: Some(decision),
                }) = serde_json::from_str(&answer)
                {
                    decisions.push((extension, decision));
                }
            }
            combine(stage, is_document, headers, &decisions)
        }))
    }
}

/// With the scheme of a page for a WebSocket. None for addresses that are not on the web.
fn web_address(url: &Url) -> Option<Url> {
    let scheme = match url.scheme() {
        "http" | "https" => return Some(url.clone()),
        "ws" => "http",
        "wss" => "https",
        _ => return None,
    };
    let mut url = url.clone();
    url.set_scheme(scheme).ok()?;
    Some(url)
}

/// The first extension that wants something else than others gets its way, but stopping the
/// request comes first.
fn combine(
    stage: Stage,
    is_document: bool,
    original: HeaderMap,
    decisions: &[(Arc<Extension>, Decision)],
) -> Reply {
    if decisions.iter().any(|(_, d)| d.cancel == Some(true)) {
        return Reply {
            action: Action::Block,
            ..Reply::default()
        };
    }
    let mut reply = Reply::default();
    if stage == Stage::AuthRequired {
        reply.credentials = decisions.iter().find_map(|(_, decision)| {
            let credentials = decision.auth_credentials.as_ref()?;
            Some((credentials.username.clone(), credentials.password.clone()))
        });
        return reply;
    }
    if stage != Stage::BeforeSendHeaders {
        reply.action = decisions
            .iter()
            .find_map(|(extension, decision)| {
                let url = Url::parse(decision.redirect_url.as_ref()?).ok()?;
                let is_own_file = url.scheme() == SCHEME && url.host_str() == Some(&extension.id);
                if !is_own_file && !matches!(url.scheme(), "http" | "https" | "data") {
                    return None;
                }
                let url = ServoUrl::from_url(url);
                Some(
                    if is_own_file && !is_document && stage == Stage::BeforeRequest {
                        Action::Substitute(url)
                    } else {
                        Action::Redirect(url)
                    },
                )
            })
            .unwrap_or_default();
    }
    let mut headers = original.clone();
    for (_, decision) in decisions {
        let wanted = match stage {
            Stage::BeforeSendHeaders => &decision.request_headers,
            Stage::HeadersReceived => &decision.response_headers,
            _ => &None,
        };
        if let Some(wanted) = wanted {
            change_headers(&mut headers, &original, wanted);
        }
    }
    if headers != original {
        reply.headers = Some(headers);
    }
    reply
}

/// Makes the changes that lead from `original` to `wanted`, and leaves other extensions' alone.
fn change_headers(headers: &mut HeaderMap, original: &HeaderMap, wanted: &[Header]) {
    let mut new = HeaderMap::new();
    for header in wanted {
        let bytes = match (&header.binary_value, &header.value) {
            (Some(bytes), _) => bytes.as_slice(),
            (None, Some(text)) => text.as_bytes(),
            (None, None) => &[],
        };
        if let Ok(name) = HeaderName::try_from(header.name.as_str())
            && let Ok(value) = HeaderValue::from_bytes(bytes)
        {
            new.append(name, value);
        }
    }
    for name in original.keys() {
        if !new.contains_key(name) {
            headers.remove(name);
        }
    }
    for name in new.keys() {
        let values = new.get_all(name);
        if original.get_all(name) != values {
            headers.remove(name);
            for value in values {
                headers.append(name.clone(), value.clone());
            }
        }
    }
}

/// `is_request` is for headers that Chrome writes like `User-Agent`, which scripts look for.
fn headers_json(headers: &HeaderMap, is_request: bool) -> Value {
    headers
        .iter()
        .map(|(name, value)| {
            let name = if is_request {
                capitalize(name.as_str())
            } else {
                name.to_string()
            };
            match std::str::from_utf8(value.as_bytes()) {
                Ok(value) => json!({ "name": name, "value": value }),
                Err(_) => json!({ "name": name, "binaryValue": value.as_bytes() }),
            }
        })
        .collect()
}

fn capitalize(name: &str) -> String {
    let mut is_start = true;
    name.chars()
        .map(|character| {
            let character = if is_start {
                character.to_ascii_uppercase()
            } else {
                character
            };
            is_start = character == '-';
            character
        })
        .collect()
}

/// What all listeners get. The tab is only known on the main thread.
fn describe(moment: &Moment, type_index: usize, initiator: Option<&Url>) -> Map<String, Value> {
    let request = moment.request;
    let mut details = Map::new();
    let mut set = |key: &str, value: Value| {
        details.insert(key.into(), value);
    };
    let mut url = request.current_url().into_url();
    url.set_fragment(None);
    set("requestId", json!(request_id(request)));
    set("url", json!(url));
    set("method", json!(request.method.as_str()));
    set("type", json!(RESOURCE_TYPES[type_index]));
    set("timeStamp", json!(milliseconds()));
    if let Some(initiator) = initiator {
        set("initiator", json!(initiator.origin().ascii_serialization()));
    }

    let is_nested = request
        .client
        .as_ref()
        .is_some_and(|client| client.is_nested_browsing_context);
    let is_top_level = match RESOURCE_TYPES[type_index] {
        "main_frame" => true,
        "sub_frame" => false,
        _ => !is_nested,
    };
    let document = request.pipeline_id.map(WorldDocumentId);
    let frame = document.map_or(-1, |document| frame_id(document, is_top_level) as i64);
    set("frameId", json!(frame));
    // Which other frame a frame is in is not known here.
    set("parentFrameId", json!(if is_top_level { -1 } else { 0 }));
    set(
        "frameType",
        json!(if is_top_level {
            "outermost_frame"
        } else {
            "sub_frame"
        }),
    );
    set("documentLifecycle", json!("active"));
    if type_index > 1
        && let Some(document) = document
    {
        set("documentId", json!(document_id(document)));
    }

    if let Some(status) = moment.status {
        let text = String::from_utf8_lossy(status.message()).into_owned();
        set("statusCode", json!(status.raw_code()));
        set(
            "statusLine",
            json!(format!("HTTP/1.1 {} {text}", status.raw_code())),
        );
    }
    if matches!(
        moment.stage,
        Stage::BeforeRedirect | Stage::ResponseStarted | Stage::Completed | Stage::ErrorOccurred
    ) {
        set("fromCache", json!(moment.is_from_cache));
    }
    if let Some((host, port)) = moment.challenger {
        set("challenger", json!({ "host": host, "port": port }));
        set("isProxy", json!(moment.is_proxy));
        let name = match moment.is_proxy {
            true => PROXY_AUTHENTICATE,
            false => WWW_AUTHENTICATE,
        };
        let challenge = moment.headers.and_then(|headers| headers.get(name));
        let challenge = challenge.and_then(|value| value.to_str().ok());
        let (scheme, rest) = challenge
            .and_then(|text| text.split_once(' '))
            .unwrap_or((challenge.unwrap_or("basic"), ""));
        set("scheme", json!(scheme.to_ascii_lowercase()));
        let realm = rest.split_once("realm=\"").and_then(|it| it.1.split_once('"'));
        set("realm", json!(realm.map(|it| it.0).unwrap_or_default()));
    }
    if let Some(url) = moment.redirect_url {
        set("redirectUrl", json!(url.as_str()));
    }
    if let Some(error) = moment.error {
        set(
            "error",
            json!(match error {
                NetworkError::ResourceLoadError(reason) if reason == BLOCKED => {
                    "net::ERR_BLOCKED_BY_CLIENT"
                }
                NetworkError::LoadCancelled => "net::ERR_ABORTED",
                NetworkError::ContentSecurityPolicy | NetworkError::MixedContent => {
                    "net::ERR_BLOCKED_BY_CSP"
                }
                NetworkError::TooManyRedirects => "net::ERR_TOO_MANY_REDIRECTS",
                _ => "net::ERR_FAILED",
            }),
        );
    }
    details
}

/// Stays the same when the request is redirected. For a page's address the engine makes a new
/// request then, but the document is the same.
fn request_id(request: &Request) -> String {
    let id = match request.pipeline_id {
        Some(document) if matches!(request.mode, RequestMode::Navigate) => u64::from(document),
        // Scripts may take it for a number, and theirs have 53 bits.
        _ => request.id.0.as_u64_pair().1 >> 12 | 1 << 52,
    };
    id.to_string()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&'static str, &'static str)]) -> HeaderMap {
        list.iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn changes_of_two_extensions() {
        let original = headers(&[("accept", "x"), ("cookie", "a"), ("referer", "b")]);
        let mut result = original.clone();
        let wanted = |json: &str| serde_json::from_str::<Vec<Header>>(json).unwrap();
        let first = r#"[{"name":"Accept","value":"x"},{"name":"Referer","value":"c"}]"#;
        change_headers(&mut result, &original, &wanted(first));
        let second = r#"[{"name":"Accept","value":"x"},{"name":"Cookie","value":"a"},
            {"name":"Referer","value":"b"},{"name":"DNT","binaryValue":[49]}]"#;
        change_headers(&mut result, &original, &wanted(second));
        assert_eq!(
            result,
            headers(&[("accept", "x"), ("referer", "c"), ("dnt", "1")])
        );
    }

    #[test]
    fn header_names() {
        assert_eq!(capitalize("sec-fetch-mode"), "Sec-Fetch-Mode");
    }
}
