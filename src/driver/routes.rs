//! What programs do with the requests of a page: Chrome's `Fetch`, headers of their own, and being
//! offline. The network's threads ask here for each request, and wait if a program wants to decide.
//! Which addresses may be asked for at all is decided before, see `agent/requests.rs`.
//!
//! Differences to Chrome: answers of sites cannot be held or changed, and of several programs that
//! want the same request only one gets it. A cookie in an answer that a program gives is not kept.

use std::collections::{BTreeMap, HashMap};
use std::future::ready;
use std::net::SocketAddr;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use net::inspector;
use net::request_filter::{
    Action, Change, Moment, Reply, RequestFilter, Sender as Decision, Stage, Verdict, Wait, Written,
    reply_channel,
};
use net_traits::request::{Destination, Request, RequestId, RequestMode};
use serde_json::{Map, Value, json};
use servo::{EventLoopWaker, PipelineId, ServoUrl, WebViewId};
use url::Url;

use crate::agent::Requests;
use crate::inspect::{Answer, Failure};

/// The stages that this needs besides those of [`Requests`].
pub const STAGES: [Stage; 2] = [Stage::BeforeSendHeaders, Stage::AuthRequired];

/// A person may look at the request in a debugger meanwhile.
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);

/// A request that waits for a program.
pub struct Paused {
    pub tab: WebViewId,
    pub session: String,
    pub event: &'static str,
    pub params: Value,
    /// The document that it is for, or none if it is for the page of the tab.
    pub page: Option<PipelineId>,
}

pub struct Routes {
    requests: Arc<Requests>,
    state: Mutex<State>,
    paused: Mutex<Sender<Paused>>,
    waker: Mutex<Box<dyn EventLoopWaker>>,
}

#[derive(Default)]
struct State {
    tabs: HashMap<WebViewId, Wishes>,
    waiting: HashMap<String, Waiting>,
    /// How the headers of requests that went on are different.
    changes: HashMap<RequestId, Vec<(HeaderName, Option<HeaderValue>)>>,
}

#[derive(Default)]
struct Wishes {
    sessions: BTreeMap<String, Wish>,
    headers: Vec<(HeaderName, HeaderValue)>,
    is_offline: bool,
}

struct Wish {
    patterns: Vec<Pattern>,
    /// Whether it signs in for the page.
    signs_in: bool,
}

struct Pattern {
    url: String,
    kind: Option<String>,
}

struct Waiting {
    tab: WebViewId,
    session: String,
    request: RequestId,
    /// As the program knows them.
    headers: HeaderMap,
    url: Url,
    is_sign_in: bool,
    decision: Decision<Reply>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params.get(name)?.as_str()
}

fn invalid(what: &str) -> Failure {
    Failure { code: -32602, message: format!("Invalid parameters: {what}") }
}

/// A list of `{name, value}`.
fn headers_in(list: &Value) -> Result<Vec<(HeaderName, HeaderValue)>, Failure> {
    let entry = |entry: &Value| {
        let name = HeaderName::from_bytes(text(entry, "name")?.as_bytes()).ok()?;
        let value = text(entry, "value")?;
        // Chrome puts several of the same name into one, with a line for each.
        let values = value.split('\n').map(|line| header_value(line.trim_end_matches('\r')));
        values.map(|value| Some((name.clone(), value?))).collect::<Option<Vec<_>>>()
    };
    let list = list.as_array().into_iter().flatten().map(entry);
    let list = list.collect::<Option<Vec<_>>>().ok_or_else(|| invalid("headers"))?;
    Ok(list.into_iter().flatten().collect())
}

fn header_value(text: &str) -> Option<HeaderValue> {
    HeaderValue::from_bytes(text.as_bytes()).ok()
}

fn bytes_in(params: &Value, name: &str) -> Result<Option<Vec<u8>>, Failure> {
    let Some(text) = text(params, name) else { return Ok(None) };
    BASE64_STANDARD.decode(text).map(Some).map_err(|_| invalid(name))
}

/// `*` stands for any text, `?` for any letter, and `\` takes that from the next one.
fn fits(pattern: &str, text: &str) -> bool {
    let (pattern, text): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut at, mut place) = (0, 0);
    // Where to go on if this does not work out: after the last star, one letter later.
    let mut again = None;
    loop {
        let (wanted, length) = match pattern.get(at) {
            Some('*') => {
                again = Some((at + 1, place));
                at += 1;
                continue;
            }
            Some('?') => (None, 1),
            Some('\\') if at + 1 < pattern.len() => (Some(Some(pattern[at + 1])), 2),
            Some(letter) => (Some(Some(*letter)), 1),
            None => (Some(None), 0),
        };
        let there = text.get(place).copied();
        if wanted.is_none_or(|wanted| wanted == there) && (there.is_some() || length == 0) {
            if there.is_none() {
                return true;
            }
            at += length;
            place += 1;
            continue;
        }
        match &mut again {
            Some((after, from)) if *from < text.len() => {
                *from += 1;
                (at, place) = (*after, *from);
            }
            _ => return false,
        }
    }
}

/// The words of Chrome's `Network.ErrorReason`, as Chrome shows them.
fn reason(name: &str) -> Option<&'static str> {
    Some(match name {
        "Failed" => "net::ERR_FAILED",
        "Aborted" => "net::ERR_ABORTED",
        "TimedOut" => "net::ERR_TIMED_OUT",
        "AccessDenied" => "net::ERR_ACCESS_DENIED",
        "ConnectionClosed" => "net::ERR_CONNECTION_CLOSED",
        "ConnectionReset" => "net::ERR_CONNECTION_RESET",
        "ConnectionRefused" => "net::ERR_CONNECTION_REFUSED",
        "ConnectionAborted" => "net::ERR_CONNECTION_ABORTED",
        "ConnectionFailed" => "net::ERR_CONNECTION_FAILED",
        "NameNotResolved" => "net::ERR_NAME_NOT_RESOLVED",
        "InternetDisconnected" => "net::ERR_INTERNET_DISCONNECTED",
        "AddressUnreachable" => "net::ERR_ADDRESS_UNREACHABLE",
        "BlockedByClient" => "net::ERR_BLOCKED_BY_CLIENT",
        "BlockedByResponse" => "net::ERR_BLOCKED_BY_RESPONSE",
        _ => return None,
    })
}

/// The same for all steps of a request.
fn name_of(request: &Request) -> String {
    format!("interception-{}", request.id.0)
}

impl Routes {
    pub fn new(
        requests: Arc<Requests>,
        paused: Sender<Paused>,
        waker: Box<dyn EventLoopWaker>,
    ) -> Self {
        Self {
            requests,
            state: Mutex::default(),
            paused: Mutex::new(paused),
            waker: Mutex::new(waker),
        }
    }

    // Programs

    pub fn call(&self, tab: WebViewId, session: &str, name: &str, params: &Value) -> Answer {
        match name {
            "enable" => {
                let patterns = params["patterns"].as_array().map(Vec::as_slice);
                let any = [json!({})];
                let mut wanted = Vec::new();
                for pattern in patterns.unwrap_or(&any) {
                    if text(pattern, "requestStage") == Some("Response") {
                        let message = "Sanderling cannot do this yet: changing the answers of sites";
                        return Err(Failure::new(message));
                    }
                    wanted.push(Pattern {
                        url: text(pattern, "urlPattern").unwrap_or("*").to_owned(),
                        kind: text(pattern, "resourceType").map(str::to_owned),
                    });
                }
                let signs_in = params["handleAuthRequests"] == true;
                let wish = Wish { patterns: wanted, signs_in };
                let mut state = lock(&self.state);
                state.tabs.entry(tab).or_default().sessions.insert(session.to_owned(), wish);
            }
            "disable" => self.leave(tab, session),
            "continueRequest" | "fulfillRequest" | "failRequest" | "continueWithAuth" => {
                let id = text(params, "requestId").unwrap_or_default();
                let mut state = lock(&self.state);
                let is_sign_in = name == "continueWithAuth";
                let is_there = (state.waiting.get(id))
                    .is_some_and(|it| it.session == session && it.is_sign_in == is_sign_in);
                if !is_there {
                    return Err(Failure { code: -32602, message: "Invalid InterceptionId.".into() });
                }
                // A mistake leaves it waiting, so that the program can try again.
                let reply = match name {
                    "continueRequest" => self.go_on(&mut state, id, params)?,
                    "fulfillRequest" => written(&state.waiting[id].url, params)?,
                    "failRequest" => {
                        let reason = text(params, "errorReason").and_then(reason);
                        let reason = reason.ok_or_else(|| invalid("errorReason"))?;
                        Reply { action: Action::Fail(reason.into()), ..Reply::default() }
                    }
                    _ => signed_in(&params["authChallengeResponse"])?,
                };
                if let Some(waiting) = state.waiting.remove(id) {
                    let _ = waiting.decision.send(reply);
                }
            }
            _ => return Err(Failure::unknown_method(&format!("Fetch.{name}"))),
        }
        Ok(json!({}))
    }

    fn go_on(&self, state: &mut State, id: &str, params: &Value) -> Result<Reply, Failure> {
        if params["interceptResponse"] == true {
            let message = "Sanderling cannot do this yet: changing the answers of sites";
            return Err(Failure::new(message));
        }
        let waiting = &state.waiting[id];
        let mut change = Change::default();
        if let Some(url) = text(params, "url") {
            let url = Url::parse(url).ok().filter(|url| matches!(url.scheme(), "http" | "https"));
            let url = url.ok_or_else(|| invalid("url"))?;
            // It is the program that wants this address, not the page.
            self.requests.choose(&url);
            change.url = Some(ServoUrl::from_url(url));
        }
        if let Some(method) = text(params, "method") {
            let method = Method::from_bytes(method.as_bytes()).map_err(|_| invalid("method"))?;
            change.method = Some(method);
        }
        change.body = bytes_in(params, "postData")?;
        if params["headers"].is_array() {
            let wanted = headers_in(&params["headers"])?;
            let gone = waiting.headers.keys();
            let gone = gone.filter(|name| !wanted.iter().any(|(other, _)| other == *name));
            let mut changes: Vec<_> = gone.map(|name| (name.clone(), None)).collect();
            for (name, value) in wanted {
                // The network knows these better.
                let is_kept = [header::HOST, header::CONTENT_LENGTH, header::TRANSFER_ENCODING];
                if waiting.headers.get(&name) != Some(&value) && !is_kept.contains(&name) {
                    changes.push((name, Some(value)));
                }
            }
            let request = waiting.request;
            state.changes.insert(request, changes);
        }
        Ok(Reply { change: Some(change), ..Reply::default() })
    }

    /// Lets go of what a session holds.
    pub fn leave(&self, tab: WebViewId, session: &str) {
        let mut state = lock(&self.state);
        if let Some(wishes) = state.tabs.get_mut(&tab) {
            wishes.sessions.remove(session);
        }
        // Requests go on once nobody can answer any more.
        state.waiting.retain(|_, waiting| waiting.session != session);
    }

    pub fn close(&self, tab: WebViewId) {
        let mut state = lock(&self.state);
        state.tabs.remove(&tab);
        state.waiting.retain(|_, waiting| waiting.tab != tab);
    }

    pub fn set_headers(&self, tab: WebViewId, headers: &Value) -> Answer {
        let named = headers.as_object().into_iter().flatten();
        let list = named.map(|(name, value)| json!({ "name": name, "value": value })).collect();
        let headers = headers_in(&list)?;
        lock(&self.state).tabs.entry(tab).or_default().headers = headers;
        Ok(json!({}))
    }

    pub fn set_offline(&self, tab: WebViewId, is_offline: bool) {
        lock(&self.state).tabs.entry(tab).or_default().is_offline = is_offline;
    }

    // Requests

    fn pause(&self, tab: WebViewId, moment: &Moment) -> Option<Wait> {
        let request = moment.request;
        let url = request.current_url();
        let is_sign_in = moment.stage == Stage::AuthRequired;
        let mut state = lock(&self.state);
        let wishes = state.tabs.get(&tab)?;
        if wishes.is_offline && !is_sign_in {
            let action = Action::Fail("net::ERR_INTERNET_DISCONNECTED".into());
            return Some(Box::pin(ready(Reply { action, ..Reply::default() })));
        }
        if wishes.sessions.is_empty() || !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let (name, kind) = inspector::about(request)?;
        let session = wishes.sessions.iter().find(|(_, wish)| match is_sign_in {
            true => wish.signs_in,
            false => wish.patterns.iter().any(|pattern| {
                pattern.kind.as_deref().is_none_or(|wanted| wanted == kind)
                    && fits(&pattern.url, url.as_str())
            }),
        });
        let session = session?.0.clone();
        let id = name_of(request);
        let mut params = json!({
            "requestId": id,
            "request": described(request, moment.body),
            "resourceType": kind,
        });
        if is_sign_in {
            params["authChallenge"] = challenge(moment);
        } else {
            params["networkId"] = (&*name).into();
        }
        let (decision, decided) = reply_channel();
        let waiting = Waiting {
            tab,
            session: session.clone(),
            request: request.id,
            headers: request.headers.clone(),
            url: url.as_url().clone(),
            is_sign_in,
            decision,
        };
        state.waiting.insert(id, waiting);
        drop(state);
        let is_whole_tab =
            request.mode == RequestMode::Navigate && request.destination == Destination::Document;
        let paused = Paused {
            tab,
            session,
            event: if is_sign_in { "Fetch.authRequired" } else { "Fetch.requestPaused" },
            params,
            page: request.pipeline_id.filter(|_| !is_whole_tab),
        };
        let _ = lock(&self.paused).send(paused);
        lock(&self.waker).wake();
        Some(Box::pin(async move { decided.await.unwrap_or_default() }))
    }

    /// The headers that a request leaves with, if they are different.
    fn headers_for(&self, tab: WebViewId, request: &Request) -> Option<HeaderMap> {
        let state = lock(&self.state);
        let own = state.tabs.get(&tab).map(|wishes| &wishes.headers).filter(|own| !own.is_empty());
        let changes = state.changes.get(&request.id);
        if own.is_none() && changes.is_none() {
            return None;
        }
        let mut headers = request.headers.clone();
        for (name, value) in own.into_iter().flatten() {
            headers.insert(name.clone(), value.clone());
        }
        let changes = changes.map(Vec::as_slice).unwrap_or_default();
        for (name, _) in changes {
            headers.remove(name);
        }
        for (name, value) in changes {
            if let Some(value) = value {
                headers.append(name.clone(), value.clone());
            }
        }
        Some(headers)
    }
}

fn described(request: &Request, body: Option<&[u8]>) -> Value {
    let mut headers = Map::new();
    for (name, value) in inspector::headers_of(&request.headers) {
        headers.insert(name, value.into());
    }
    let mut url = request.current_url().into_url();
    let fragment = url.fragment().map(|fragment| format!("#{fragment}"));
    url.set_fragment(None);
    let mut answer = json!({
        "url": url.as_str(),
        "method": request.method.as_str(),
        "headers": headers,
        "hasPostData": request.body.is_some(),
        "initialPriority": "Medium",
        "referrerPolicy": "strict-origin-when-cross-origin",
    });
    if let Some(fragment) = fragment {
        answer["urlFragment"] = fragment.into();
    }
    if let Some(body) = body {
        answer["postDataEntries"] = json!([{ "bytes": BASE64_STANDARD.encode(body) }]);
        if let Ok(text) = std::str::from_utf8(body) {
            answer["postData"] = text.into();
        }
    }
    answer
}

fn challenge(moment: &Moment) -> Value {
    let name = if moment.is_proxy { header::PROXY_AUTHENTICATE } else { header::WWW_AUTHENTICATE };
    let asked = moment.headers.and_then(|headers| headers.get(name));
    let asked = asked.and_then(|asked| asked.to_str().ok()).unwrap_or_default();
    let (scheme, rest) = asked.split_once(' ').unwrap_or((asked, ""));
    let realm = rest.split_once("realm=\"").and_then(|(_, rest)| rest.split('"').next());
    let origin = match (moment.is_proxy, moment.challenger) {
        (true, Some((host, port))) => format!("{host}:{port}"),
        _ => moment.request.current_url().origin().ascii_serialization().into_owned(),
    };
    json!({
        "source": if moment.is_proxy { "Proxy" } else { "Server" },
        "origin": origin,
        "scheme": scheme.to_ascii_lowercase(),
        "realm": realm.unwrap_or_default(),
    })
}

fn written(url: &Url, params: &Value) -> Result<Reply, Failure> {
    let code = params["responseCode"].as_u64().and_then(|code| u16::try_from(code).ok());
    let status = code.and_then(|code| StatusCode::from_u16(code).ok());
    let status = status.filter(|status| status.as_u16() >= 200);
    let status = status.ok_or_else(|| invalid("responseCode"))?;
    let mut headers = HeaderMap::new();
    if let Some(bytes) = bytes_in(params, "binaryResponseHeaders")? {
        for line in bytes.split(|byte| *byte == 0).filter(|line| !line.is_empty()) {
            let line = String::from_utf8_lossy(line);
            let (name, value) = line.split_once(':').ok_or_else(|| invalid("binaryResponseHeaders"))?;
            let name = HeaderName::from_bytes(name.trim().as_bytes());
            match (name, header_value(value.trim())) {
                (Ok(name), Some(value)) => drop(headers.append(name, value)),
                _ => return Err(invalid("binaryResponseHeaders")),
            }
        }
    }
    for (name, value) in headers_in(&params["responseHeaders"])? {
        headers.append(name, value);
    }
    let body = bytes_in(params, "body")?.unwrap_or_default();
    let place = headers.get(header::LOCATION).and_then(|place| place.to_str().ok());
    let is_redirect = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308);
    if let Some(place) = place.filter(|_| is_redirect) {
        let place = url.join(place).map_err(|_| invalid("location"))?;
        let action = Action::Redirect(ServoUrl::from_url(place));
        return Ok(Reply { action, ..Reply::default() });
    }
    let phrase = text(params, "responsePhrase").or(status.canonical_reason()).unwrap_or_default();
    let status_text = phrase.as_bytes().to_vec();
    let action = Action::Answer(Box::new(Written { status, status_text, headers, body }));
    Ok(Reply { action, ..Reply::default() })
}

fn signed_in(answer: &Value) -> Result<Reply, Failure> {
    Ok(match text(answer, "response") {
        Some("ProvideCredentials") => {
            let part = |name| text(answer, name).unwrap_or_default().to_owned();
            let credentials = Some((part("username"), part("password")));
            Reply { credentials, ..Reply::default() }
        }
        Some("CancelAuth") => Reply { action: Action::Block, ..Reply::default() },
        Some("Default") => Reply::default(),
        _ => return Err(invalid("authChallengeResponse")),
    })
}

impl RequestFilter for Routes {
    fn check(&self, request: &Request) -> Verdict {
        self.requests.check(request)
    }

    fn check_early_page(&self, request: &Request) -> Verdict {
        self.requests.check_early_page(request)
    }

    fn check_addresses(&self, host: &str, addresses: &mut Vec<SocketAddr>) {
        self.requests.check_addresses(host, addresses);
    }

    fn is_local(&self, host: &str) -> Option<bool> {
        self.requests.is_local(host)
    }

    fn wants_body(&self, request: &Request) -> bool {
        let state = lock(&self.state);
        let wishes = request.target_webview_id.and_then(|tab| state.tabs.get(&tab));
        wishes.is_some_and(|wishes| !wishes.sessions.is_empty())
    }

    fn wait_limit(&self) -> Duration {
        LONGEST_WAIT
    }

    fn watch(&self, moment: Moment) -> Option<Wait> {
        self.requests.watch(moment.clone());
        let request = moment.request;
        let tab = request.target_webview_id?;
        match moment.stage {
            Stage::BeforeRequest | Stage::AuthRequired => self.pause(tab, &moment),
            Stage::BeforeSendHeaders => {
                let headers = Some(self.headers_for(tab, request)?);
                Some(Box::pin(ready(Reply { headers, ..Reply::default() })))
            }
            Stage::Completed | Stage::ErrorOccurred => {
                let mut state = lock(&self.state);
                state.changes.remove(&request.id);
                // One that was cancelled while it waited.
                if !state.waiting.is_empty() {
                    state.waiting.remove(&name_of(request));
                }
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_fit() {
        for (pattern, text, does) in [
            ("*", "", true),
            ("*", "http://a.test/", true),
            ("http://*/data", "http://a.test/x/data", true),
            ("http://*/data", "http://a.test/data/x", false),
            ("*.png?", "http://a.test/b.png1", true),
            ("*.png\\?*", "http://a.test/b.png?1", true),
            ("*.png\\?*", "http://a.test/b.png1", false),
            ("a*b*c", "aXbXbc", true),
            ("abc", "abcd", false),
            ("abc?", "abc", false),
            ("", "", true),
            ("", "a", false),
        ] {
            assert_eq!(fits(pattern, text), does, "{pattern} {text}");
        }
    }

    #[test]
    fn answers_are_read() {
        let url = Url::parse("http://a.test/x/y").unwrap();
        let answer = written(&url, &json!({
            "responseCode": 201, "body": "aGk=",
            "responseHeaders": [{ "name": "X-Two", "value": "1\n2" }],
        }));
        let Action::Answer(answer) = answer.unwrap().action else { panic!() };
        assert_eq!((answer.status.as_u16(), &*answer.body), (201, &b"hi"[..]));
        assert_eq!(answer.headers.get_all("x-two").iter().count(), 2);
        let there = json!({ "responseCode": 302, "responseHeaders": [{ "name": "location", "value": "z" }] });
        let Action::Redirect(there) = written(&url, &there).unwrap().action else { panic!() };
        assert_eq!(there.as_str(), "http://a.test/x/z");
        assert!(written(&url, &json!({ "responseCode": 99 })).is_err());
        assert!(written(&url, &json!({ "responseCode": 200, "body": "?" })).is_err());
        assert!(headers_in(&json!([{ "name": "a b", "value": "" }])).is_err());
    }
}
