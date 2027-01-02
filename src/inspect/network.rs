//! Chrome's `Network`: what a tab asks the network for, its frames and workers included. The engine
//! says what happens (`inspector.rs` in servo-net), and this puts it into the words of the protocol.
//!
//! Differences to Chrome: `XMLHttpRequest` counts as `Fetch`. Looking up names and connecting are
//! not in `timing`, as the engine does not know them for a single request. The answer of a page has
//! `isDownload` if it goes to a file. What a WebSocket says is cut off if it is long, and
//! `payloadLength` is the size of all of it. `webSocketCreated` has a `timestamp`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use net::inspector::{self, Answered, Asked, News, Source, Times, WEB_SOCKET, Wake, What, Words};
use serde_json::{Map, Value, json};
use servo::{EventLoopWaker, WebViewId, WorldDocumentId};

use super::{Answer, Failure};

/// More than there are bodies in most cases. Without its encoding, a text is given as bytes.
const MOST_CHARSETS: usize = 5000;

#[derive(Default)]
pub struct Network {
    /// The tabs that somebody wants to know about, and whether they may use the cache.
    tabs: RefCell<HashMap<WebViewId, bool>>,
    /// The WebSockets, whose events have names of their own.
    talks: RefCell<HashSet<(WebViewId, Arc<str>)>>,
    /// The encodings of answers that are not in UTF-8.
    charsets: RefCell<HashMap<(WebViewId, Arc<str>), String>>,
    waker: RefCell<Option<Wake>>,
    /// What the names of frames start with. See `nameOfFrame` in `page.js`.
    frames_start: String,
    /// Whether there may be something to read, so that this can be asked often.
    is_on: Cell<bool>,
}

impl Network {
    pub fn named(frames_start: String) -> Self {
        Self { frames_start, ..Self::default() }
    }

    /// The name that programs know a frame by, from the engine's.
    pub fn name_of_frame(&self, id: String) -> String {
        if self.frames_start.is_empty() {
            return id;
        }
        let mut name = self.frames_start.clone();
        for part in id.split(|letter: char| !letter.is_ascii_digit()) {
            if !part.is_empty() {
                name.push('-');
                name.push_str(part);
            }
        }
        name
    }

    /// Wakes up whoever calls [`Network::drain`], from other threads.
    pub fn set_waker(&self, waker: Box<dyn EventLoopWaker>) {
        self.waker.replace(Some(Arc::new(move || waker.wake())));
    }

    /// Whether a method is one of those in here. Others of `Network` are about cookies.
    pub fn answers(method: &str) -> bool {
        matches!(
            method,
            "Network.enable"
                | "Network.disable"
                | "Network.setCacheDisabled"
                | "Network.getResponseBody"
                | "Network.getRequestPostData"
        )
    }

    pub fn call(
        &self,
        tab: WebViewId,
        method: &str,
        params: &Value,
        done: impl FnOnce(Answer) + 'static,
    ) {
        done(self.answer(tab, method, params));
    }

    fn answer(&self, tab: WebViewId, method: &str, params: &Value) -> Answer {
        let request = || {
            let id = params.get("requestId").and_then(Value::as_str);
            id.ok_or_else(|| Failure { code: -32602, message: "requestId is missing".into() })
        };
        match method {
            "Network.enable" => {
                let mut tabs = self.tabs.borrow_mut();
                let is_new = !tabs.contains_key(&tab);
                tabs.entry(tab).or_insert(true);
                drop(tabs);
                if is_new {
                    let wake = self.waker.borrow().clone();
                    inspector::watch(tab, wake.unwrap_or_else(|| Arc::new(|| {})));
                    self.is_on.set(true);
                }
            }
            "Network.disable" => self.stop(tab),
            "Network.setCacheDisabled" => {
                let is_off = params.get("cacheDisabled").and_then(Value::as_bool);
                let Some(is_off) = is_off else {
                    return Err(Failure { code: -32602, message: "cacheDisabled is missing".into() });
                };
                let mut tabs = self.tabs.borrow_mut();
                let Some(uses_cache) = tabs.get_mut(&tab) else {
                    return Err(Failure::new("Network domain is not enabled"));
                };
                *uses_cache = !is_off;
                inspector::turn_cache(tab, !is_off);
            }
            "Network.getResponseBody" => {
                let id = request()?;
                let bytes = inspector::body(tab, id).map_err(Failure::new)?;
                let charsets = self.charsets.borrow();
                let charset = charsets.get(&(tab, id.into())).map(String::as_str);
                let (body, is_encoded) = match decoded(bytes, charset) {
                    Ok(text) => (text, false),
                    Err(bytes) => (BASE64_STANDARD.encode(bytes), true),
                };
                return Ok(json!({ "body": body, "base64Encoded": is_encoded }));
            }
            "Network.getRequestPostData" => {
                let bytes = inspector::post_data(tab, request()?).map_err(Failure::new)?;
                return Ok(match text(bytes) {
                    Ok(text) => json!({ "postData": text, "base64Encoded": false }),
                    Err(bytes) => {
                        json!({ "postData": BASE64_STANDARD.encode(bytes), "base64Encoded": true })
                    }
                });
            }
            _ => return Err(Failure::unknown_method(method)),
        }
        Ok(json!({}))
    }

    /// Whether a tab's requests are being followed.
    pub fn is_enabled(&self, tab: WebViewId) -> bool {
        self.tabs.borrow().contains_key(&tab)
    }

    pub fn stop(&self, tab: WebViewId) {
        if self.tabs.borrow_mut().remove(&tab).is_some() {
            inspector::unwatch(tab);
            self.talks.borrow_mut().retain(|(of, _)| *of != tab);
            self.charsets.borrow_mut().retain(|(of, _), _| *of != tab);
        }
        self.is_on.set(!self.tabs.borrow().is_empty());
    }

    /// Stops for the tabs that nobody watches any more.
    pub fn keep(&self, is_watched: impl Fn(WebViewId) -> bool) {
        if self.is_on.get() {
            let tabs: Vec<_> = self.tabs.borrow().keys().copied().collect();
            for tab in tabs.into_iter().filter(|tab| !is_watched(*tab)) {
                self.stop(tab);
            }
        }
    }

    /// Passes on what has happened since the last time. `frame_of` knows the frame of a document.
    pub fn drain(
        &self,
        frame_of: impl Fn(WorldDocumentId) -> Option<String>,
        mut emit: impl FnMut(WebViewId, &str, Value),
    ) {
        if !self.is_on.get() {
            return;
        }
        for news in inspector::take(|tab| self.is_enabled(tab)) {
            let tab = news.tab;
            self.tell(news, &frame_of, &mut |method, params| emit(tab, method, params));
        }
    }

    fn tell(
        &self,
        news: News,
        frame_of: &impl Fn(WorldDocumentId) -> Option<String>,
        emit: &mut impl FnMut(&str, Value),
    ) {
        let News { tab, request: id, time, what } = news;
        let key = (tab, id.clone());
        let id = &*id;
        match what {
            What::Asked(asked) if asked.kind == WEB_SOCKET => {
                if self.talks.borrow_mut().insert(key) {
                    let initiator = json!({ "type": asked.initiator });
                    let mut params = json!({
                        "requestId": id, "url": asked.url, "initiator": initiator, "timestamp": time,
                        "documentURL": asked.document_url,
                    });
                    // Ours: whose it is.
                    if let Some(frame) = asked.page.and_then(|page| frame_of(WorldDocumentId(page))) {
                        params["frameId"] = frame.into();
                    }
                    emit("Network.webSocketCreated", params);
                }
            }
            What::Asked(asked) => {
                let own = asked.frame.clone().map(|frame| self.name_of_frame(frame));
                let frame = own.or_else(|| frame_of(WorldDocumentId(asked.page?)));
                emit("Network.requestWillBeSent", request_params(id, time, *asked, frame));
            }
            What::Sent(headers) => {
                let headers = object(&headers);
                if self.talks.borrow().contains(&key) {
                    let params = json!({
                        "requestId": id, "timestamp": time, "request": { "headers": headers },
                    });
                    return emit("Network.webSocketWillSendHandshakeRequest", params);
                }
                let params = json!({
                    "requestId": id, "headers": headers, "associatedCookies": [],
                });
                emit("Network.requestWillBeSentExtraInfo", params);
            }
            What::Answered(answer) if answer.kind == WEB_SOCKET => {
                let response = json!({
                    "status": answer.status,
                    "statusText": answer.status_text,
                    "headers": object(&answer.headers),
                });
                let params = json!({ "requestId": id, "timestamp": time, "response": response });
                emit("Network.webSocketHandshakeResponseReceived", params);
            }
            What::Answered(answer) => {
                if !answer.charset.is_empty() && !answer.charset.eq_ignore_ascii_case("utf-8") {
                    let mut charsets = self.charsets.borrow_mut();
                    if charsets.len() >= MOST_CHARSETS {
                        charsets.clear();
                    }
                    charsets.insert(key, answer.charset.clone());
                }
                let mut params = json!({
                    "requestId": id,
                    "timestamp": time,
                    "type": answer.kind,
                    "response": response(&answer),
                    "hasExtraInfo": false,
                });
                if answer.is_download {
                    params["isDownload"] = true.into();
                }
                emit("Network.responseReceived", params);
            }
            What::Finished(sizes) => {
                let params = json!({
                    "requestId": id,
                    "timestamp": time,
                    "encodedDataLength": sizes.transferred,
                    "decodedDataLength": sizes.decoded,
                });
                emit("Network.loadingFinished", params);
            }
            What::Failed(failed) if failed.kind == WEB_SOCKET => {
                self.talks.borrow_mut().remove(&key);
                let params =
                    json!({ "requestId": id, "timestamp": time, "errorMessage": failed.reason });
                emit("Network.webSocketFrameError", params);
                let params = json!({ "requestId": id, "timestamp": time });
                emit("Network.webSocketClosed", params);
            }
            What::Failed(failed) => {
                let mut params = json!({
                    "requestId": id,
                    "timestamp": time,
                    "type": failed.kind,
                    "errorText": failed.reason,
                    "canceled": failed.is_cancelled,
                });
                if let Some(blocked) = failed.blocked {
                    params["blockedReason"] = blocked.into();
                }
                emit("Network.loadingFailed", params);
            }
            What::Said(words) => {
                let method = match words.is_from_page {
                    true => "Network.webSocketFrameSent",
                    false => "Network.webSocketFrameReceived",
                };
                let params =
                    json!({ "requestId": id, "timestamp": time, "response": frame(words) });
                emit(method, params);
            }
            What::Closed => {
                self.talks.borrow_mut().remove(&key);
                emit("Network.webSocketClosed", json!({ "requestId": id, "timestamp": time }));
            }
        }
    }
}

/// Text if it is some, or else the bytes again.
fn text(bytes: Vec<u8>) -> Result<String, Vec<u8>> {
    if bytes.contains(&0) {
        return Err(bytes);
    }
    String::from_utf8(bytes).map_err(|error| error.into_bytes())
}

/// The same for a text in another encoding, if the server has said which.
fn decoded(bytes: Vec<u8>, charset: Option<&str>) -> Result<String, Vec<u8>> {
    text(bytes).or_else(|bytes| {
        let encoding = charset.and_then(|name| encoding_rs::Encoding::for_label(name.as_bytes()));
        match encoding.map(|encoding| encoding.decode(&bytes)) {
            Some((text, _, false)) => Ok(text.into_owned()),
            _ => Err(bytes),
        }
    })
}

/// Headers with the same name are one, with a line for each value.
fn object(headers: &[(String, String)]) -> Value {
    let mut all = Map::new();
    for (name, value) in headers {
        match all.get_mut(name) {
            Some(Value::String(before)) => {
                before.push('\n');
                before.push_str(value);
            }
            _ => {
                all.insert(name.clone(), value.as_str().into());
            }
        }
    }
    all.into()
}

fn request_params(id: &str, time: f64, asked: Asked, frame: Option<String>) -> Value {
    let (url, fragment) = match asked.url.split_once('#') {
        Some((url, fragment)) => (url, Some(format!("#{fragment}"))),
        None => (asked.url.as_str(), None),
    };
    let mut request = json!({
        "url": url,
        "method": asked.method,
        "headers": object(&asked.headers),
        "hasPostData": asked.has_body,
    });
    if let Some(fragment) = fragment {
        request["urlFragment"] = fragment.into();
    }
    let mut params = json!({
        "requestId": id,
        "loaderId": &*asked.loader,
        "documentURL": asked.document_url,
        "request": request,
        "timestamp": time,
        "wallTime": asked.wall_time,
        "initiator": { "type": asked.initiator },
        "type": asked.kind,
        "redirectHasExtraInfo": false,
    });
    if let Some(answer) = asked.redirect {
        params["redirectResponse"] = response(&answer);
    }
    if let Some(frame) = frame {
        params["frameId"] = frame.into();
    }
    params
}

fn response(answer: &Answered) -> Value {
    let is_secure = answer.url.starts_with("https:");
    let mut response = json!({
        "url": answer.url,
        "status": answer.status,
        "statusText": answer.status_text,
        "headers": object(&answer.headers),
        "mimeType": answer.mime_type,
        "charset": answer.charset,
        "connectionReused": false,
        "connectionId": 0,
        "fromDiskCache": answer.source == Source::Cache,
        "fromServiceWorker": false,
        "fromPrefetchCache": answer.source == Source::Early,
        "encodedDataLength": 0,
        "securityState": if is_secure && answer.is_encrypted { "secure" } else { "unknown" },
    });
    // From the cache there is none.
    if let Some(protocol) = answer.protocol {
        response["protocol"] = protocol.into();
    }
    if let Some(timing) = timing(&answer.times) {
        response["timing"] = timing;
    }
    response
}

/// Milliseconds since `requestTime`, or -1 for what is not known.
fn timing(times: &Times) -> Option<Value> {
    let (sent, answered) = (times.sent?, times.answered?);
    let since = |time: f64| (time - times.asked) * 1000.;
    let mut timing = json!({
        "requestTime": times.asked,
        "sendStart": since(sent),
        "sendEnd": since(sent),
        "receiveHeadersStart": since(answered),
        "receiveHeadersEnd": since(answered),
        "pushStart": 0,
        "pushEnd": 0,
    });
    for name in [
        "proxyStart", "proxyEnd", "dnsStart", "dnsEnd", "connectStart", "connectEnd", "sslStart",
        "sslEnd", "workerStart", "workerReady",
    ] {
        timing[name] = (-1).into();
    }
    Some(timing)
}

/// As in Chrome, 1 is for text, and 2 for bytes in base64.
fn frame(words: Words) -> Value {
    let payload = match words.is_text {
        // The end can be in the middle of a letter.
        true => String::from_utf8_lossy(&words.bytes).into_owned(),
        false => BASE64_STANDARD.encode(&words.bytes),
    };
    json!({
        "opcode": if words.is_text { 1 } else { 2 },
        "mask": words.is_from_page,
        "payloadData": payload,
        "payloadLength": words.length,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_with_the_same_name_are_one() {
        let headers = [("set-cookie", "a=1"), ("etag", "x"), ("set-cookie", "b=2")];
        let headers = headers.map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(object(&headers), json!({ "set-cookie": "a=1\nb=2", "etag": "x" }));
    }

    #[test]
    fn only_text_is_passed_on_as_text() {
        assert_eq!(text("Tür".into()), Ok("Tür".into()));
        assert_eq!(text(vec![0x89, b'P']), Err(vec![0x89, b'P']));
        assert_eq!(text(vec![b'a', 0]), Err(vec![b'a', 0]));
        assert_eq!(decoded(vec![0xfc], Some("iso-8859-1")), Ok("ü".into()));
        assert_eq!(decoded(vec![0xfc], None), Err(vec![0xfc]));
    }

    #[test]
    fn times_count_from_the_request() {
        let times = Times { asked: 10., sent: Some(10.25), answered: Some(10.5) };
        let known = timing(&times).unwrap();
        assert_eq!(known["requestTime"], 10.);
        assert_eq!(known["sendStart"], 250.);
        assert_eq!(known["receiveHeadersEnd"], 500.);
        assert_eq!(known["dnsStart"], -1);
        assert_eq!(timing(&Times { answered: None, ..times }), None);
    }

    #[test]
    fn frames_say_what_they_are() {
        let words = Words { is_from_page: true, is_text: false, bytes: vec![1, 2, 3], length: 9 };
        let frame = frame(words);
        assert_eq!((&frame["opcode"], &frame["payloadData"]), (&json!(2), &json!("AQID")));
        assert_eq!(frame["payloadLength"], 9);
    }
}
