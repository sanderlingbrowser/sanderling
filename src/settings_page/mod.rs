//! The settings as a page of the browser's own, at `sanderling://settings`. What it shows and does
//! is in `browser/settings_page.rs`.
//!
//! It is an ordinary page, so it scrolls, takes text and follows the colours of the system without
//! code of its own for that. It asks the browser by fetching an address with the question in it.
//! Only the browser opens it: an address from a web page, in a frame or as a link leads nowhere, and
//! neither extensions nor web pages can ask anything.
//!
//! It also serves the page with what is new, see `whats_new`, which cannot ask either, the one
//! for reporting a problem, see `report_page`, the one for reading, see `reader`, the one for
//! somebody new, see `welcome`, the one of the focus mode, see `focus_page`, and the one with the
//! memory of each site, see `memory_page`, which ask questions of their own. The page with 3D models, see `model_page`, cannot ask.

use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use http::{HeaderValue, StatusCode};
use net_traits::request::{Destination, Origin};
use percent_encoding::percent_decode_str;
use serde_json::Value;
use servo::protocol_handler::{
    DoneChannel, FetchContext, NetworkError, ProtocolHandler, Request, ResourceFetchTiming,
    Response, ResponseBody,
};
use servo::{EventLoopWaker, WebViewId};
use tokio::sync::{Semaphore, oneshot};
use url::Url;

use sanderling::ad_block::AdBlocker;

use crate::{focus_page, memory_page, model_page, reader, report_page, walk_page, welcome, whats_new};

pub const SCHEME: &str = "sanderling";
const HOST: &str = "settings";
/// Where the page asks. The question is the query, as JSON.
const ASK: &str = "/_ask";

const HTML: &str = "text/html; charset=utf-8";
const PAGE: &str = include_str!("page.html");
const STYLE: &str = include_str!("page.css");
const SCRIPT: &str = include_str!("page.js");

/// Nothing but its own files. Icons of extensions are in the answers.
const POLICY: &str = "default-src 'none'; script-src sanderling://settings/page.js; \
    style-src sanderling://settings/page.css; img-src data:; connect-src sanderling://settings; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Finds a file of a page by its path, with its type.
type Files = fn(&str) -> Option<(&'static [u8], &'static str)>;

/// The address of a part of the settings, such as "privacy". An empty name is the start.
pub fn address(part: &str) -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/{part}")).expect("the parts have simple names")
}

/// Whether this is one of the browser's own pages.
pub fn is_own(url: &Url) -> bool {
    url.scheme() == SCHEME
}

/// Whether this is a part of the settings.
pub fn is_settings(url: &Url) -> bool {
    is_own(url) && url.host_str() == Some(HOST)
}

/// The pages that ask something.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asker {
    Settings,
    Report,
    Reader,
    Welcome,
    Focus,
    Memory,
}

/// What the page wants to know or to change.
pub struct Question {
    pub from: Asker,
    /// The tab that asks.
    pub tab: WebViewId,
    pub content: Value,
    answer: oneshot::Sender<Value>,
}

impl Question {
    pub fn answer(self, answer: Value) {
        // The page may be gone.
        let _ = self.answer.send(answer);
    }
}

/// Serves the page and hands over its questions.
pub struct SettingsPage {
    questions: Mutex<Sender<Question>>,
    waker: Mutex<Box<dyn EventLoopWaker>>,
    /// Knows the maps that one can walk in.
    ad_blocker: Arc<AdBlocker>,
}

impl SettingsPage {
    pub fn new(
        waker: Box<dyn EventLoopWaker>,
        ad_blocker: Arc<AdBlocker>,
    ) -> (Self, Receiver<Question>) {
        let (sender, questions) = channel();
        let page = Self {
            questions: Mutex::new(sender),
            waker: Mutex::new(waker),
            ad_blocker,
        };
        (page, questions)
    }

    /// Returns where the answer will be.
    fn ask(&self, from: Asker, tab: WebViewId, content: Value) -> oneshot::Receiver<Value> {
        let (answer, answered) = oneshot::channel();
        let question = Question {
            from,
            tab,
            content,
            answer,
        };
        let questions = self
            .questions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if questions.send(question).is_ok() {
            let waker = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
            waker.wake();
        }
        answered
    }
}

impl ProtocolHandler for SettingsPage {
    fn load<'a>(
        &'a self,
        request: &'a mut Request,
        _: &mut DoneChannel,
        _: &FetchContext,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        let url = request.current_url();
        let host = url.host_str().unwrap_or_default();
        // Each of the pages only reaches its own files.
        if !matches!(
            host,
            HOST | whats_new::HOST
                | report_page::HOST
                | reader::HOST
                | focus_page::HOST
                | memory_page::HOST
                | model_page::HOST
                | walk_page::HOST
                | welcome::HOST
        ) || (host == model_page::HOST && !model_page::IS_ON)
            || (host == walk_page::HOST && !sanderling::maps::IS_ON)
            || !is_from(&request.origin, host) {
            return Box::pin(ready(failure("only the browser opens its own pages")));
        }
        let is_page = request.destination == Destination::Document;
        if host == whats_new::HOST {
            let file = match is_page {
                true => Some((whats_new::PAGE.as_bytes(), HTML)),
                false => whats_new::file(url.path()),
            };
            return Box::pin(ready(match file {
                Some((content, mime)) => respond(request, content, mime, whats_new::POLICY),
                None => failure("there is no such file"),
            }));
        }
        if host == walk_page::HOST {
            if is_page {
                let page = walk_page::PAGE.as_bytes();
                return Box::pin(ready(respond(request, page, HTML, walk_page::POLICY)));
            }
            let ad_blocker = self.ad_blocker.clone();
            return Box::pin(async move {
                let asked = url.as_url().clone();
                // Pieces of maps come from the network, which this waits for. Only so many wait at
                // once, as others need these threads too.
                static WAITING: Semaphore = Semaphore::const_new(8);
                let _place = WAITING.acquire().await;
                let work = move || walk_page::file(&ad_blocker.maps, &asked);
                match tokio::task::spawn_blocking(work).await {
                    Ok(Some((content, mime))) => respond(request, &content, mime, walk_page::POLICY),
                    _ => failure("there is no such file"),
                }
            });
        }
        if host == model_page::HOST {
            let file = match is_page {
                true => Some((model_page::PAGE.as_bytes().into(), HTML)),
                false => model_page::file(url.path(), request.target_webview_id),
            };
            return Box::pin(ready(match file {
                Some((content, mime)) => respond(request, &content, mime, model_page::POLICY),
                None => failure("there is no such file"),
            }));
        }
        let (from, policy, files) = match host {
            report_page::HOST => (
                Asker::Report,
                report_page::POLICY,
                Some((report_page::PAGE, report_page::file as Files)),
            ),
            reader::HOST => (
                Asker::Reader,
                reader::POLICY,
                Some((reader::PAGE, reader::file as Files)),
            ),
            welcome::HOST => (
                Asker::Welcome,
                welcome::POLICY,
                Some((welcome::PAGE, welcome::file as Files)),
            ),
            focus_page::HOST => (
                Asker::Focus,
                focus_page::POLICY,
                Some((focus_page::PAGE, focus_page::file as Files)),
            ),
            memory_page::HOST => (
                Asker::Memory,
                memory_page::POLICY,
                Some((memory_page::PAGE, memory_page::file as Files)),
            ),
            _ => (Asker::Settings, POLICY, None),
        };
        if let Some((page, file)) = files.filter(|_| url.path() != ASK) {
            let file = match is_page {
                true => Some((page.as_bytes(), HTML)),
                false => file(url.path()),
            };
            return Box::pin(ready(match file {
                Some((content, mime)) => respond(request, content, mime, policy),
                None => failure("there is no such file"),
            }));
        }
        let respond = move |request: &Request, content: &str, mime| {
            respond(request, content.as_bytes(), mime, policy)
        };
        if is_page {
            return Box::pin(ready(respond(request, PAGE, HTML)));
        }
        match url.path() {
            "/page.css" => Box::pin(ready(respond(request, STYLE, "text/css; charset=utf-8"))),
            "/page.js" => Box::pin(ready(respond(
                request,
                SCRIPT,
                "text/javascript; charset=utf-8",
            ))),
            ASK => {
                let question = percent_decode_str(url.query().unwrap_or_default());
                let question = question.decode_utf8().ok();
                let question = question.and_then(|text| serde_json::from_str(&text).ok());
                let (Some(tab), Some(question)) = (request.target_webview_id, question) else {
                    return Box::pin(ready(failure("this is no question")));
                };
                let answered = self.ask(from, tab, question);
                Box::pin(async move {
                    match answered.await {
                        Ok(answer) => respond(request, &answer.to_string(), "application/json"),
                        Err(_) => failure("nobody has answered"),
                    }
                })
            }
            _ => Box::pin(ready(failure("there is no such file"))),
        }
    }

    /// The check above takes the place of the usual ones for other origins.
    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

/// Whether the page at this host itself asks, or the browser for it. The engine gives a page that the browser
/// opens the origin of its own address.
fn is_from(origin: &Origin, page: &str) -> bool {
    match origin {
        Origin::Origin(origin) => {
            origin.scheme() == Some(SCHEME)
                && origin.host().is_some_and(|host| host.to_string() == page)
        }
        Origin::Client => false,
    }
}

fn respond(request: &Request, body: &[u8], mime: &'static str, policy: &'static str) -> Response {
    let timing = ResourceFetchTiming::new(request.timing_type());
    let mut response = Response::new(request.current_url(), timing);
    *response.body.lock() = ResponseBody::Done(body.into());
    response.status = StatusCode::OK.into();
    for (name, value) in [
        (CONTENT_TYPE, mime),
        (CONTENT_SECURITY_POLICY, policy),
        (CACHE_CONTROL, "no-store"),
    ] {
        response
            .headers
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

fn failure(reason: &str) -> Response {
    Response::network_error(NetworkError::ResourceLoadError(reason.into()))
}

#[cfg(test)]
mod tests {
    use servo::ServoUrl;

    use super::*;

    #[test]
    fn only_from_here() {
        let origin = |url: &str| Origin::Origin(ServoUrl::parse(url).unwrap().origin());
        assert!(is_from(&origin("sanderling://settings/privacy"), HOST));
        assert!(is_from(&origin("sanderling://whats-new/"), whats_new::HOST));
        assert!(!is_from(&origin("sanderling://settings/"), whats_new::HOST));
        assert!(!is_from(&origin("sanderling://report/"), HOST));
        assert!(!is_from(&origin("sanderling://welcome/"), HOST));
        assert!(is_from(&origin("sanderling://welcome/"), welcome::HOST));
        assert!(!is_from(&origin("sanderling://reader/"), HOST));
        assert!(!is_from(&origin("https://report/"), report_page::HOST));
        for other in [
            "https://settings/",
            "chrome-extension://settings/a.html",
            "sanderling://other/",
            "sanderling://whats-new/",
            "data:text/html,a",
        ] {
            assert!(!is_from(&origin(other), HOST), "{other}");
        }
        assert!(!is_from(&Origin::Client, HOST));
    }

    #[test]
    fn addresses() {
        assert_eq!(address("privacy").as_str(), "sanderling://settings/privacy");
        assert_eq!(address("").as_str(), "sanderling://settings/");
        assert!(is_settings(&address("")) && !is_settings(&whats_new::address(1)));
        assert!(is_own(&address("")) && !is_own(&Url::parse("https://settings/").unwrap()));
    }
}
