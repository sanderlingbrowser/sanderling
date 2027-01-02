/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use net_traits::ReferrerPolicy;
use net_traits::cookie_context::FramePlace;
use net_traits::http_status::HttpStatus;
use net_traits::request::{CacheMode, CredentialsMode, Destination, RedirectMode, RequestMode};
use net_traits::response::{Response, ResponseBody, ResponseType};
use net_traits::service_workers::{
    HeldId, WireBody, WireBytes, WireHeaders, WireKind, WireRequest, WireResponse, held, hold,
    let_go_all_of,
};
use net_traits::sites::Sites;
use net_traits::{ResourceFetchTiming, ResourceTimingType};
use servo_base::generic_channel::{self, GenericCallback, GenericReceiver};
use servo_base::id::{PipelineId, PipelineNamespace, PipelineNamespaceId};
use servo_url::{ImmutableOrigin, ServoUrl};
use storage_traits::cache_storage::{
    CacheAnswer, CacheError, CacheId, CacheOperation as Do, CacheQuery, CacheResult,
    CacheStorageThreadHandle, CacheStorageThreadMessage,
};
use storage_traits::client_storage::{ClientStorageThreadHandle, ClientStorageThreadMessage};

// The list of public suffixes is one of its files.
use servo_default_resources as _;
use super::{LIMITS, Limits, start};
use crate::ClientStorageThreadFactory;

type Result_ = Result<CacheResult, CacheError>;

const EXACT: CacheQuery = super::EXACT;

struct Browser {
    caches: CacheStorageThreadHandle,
    client_storage: ClientStorageThreadHandle,
}

/// A page or service worker.
#[derive(Clone)]
struct Page {
    origin: ImmutableOrigin,
    place: FramePlace,
    id: PipelineId,
}

fn new_id() -> PipelineId {
    // Each test runs in a thread of its own.
    thread_local!(static ONCE: () = {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(5_000);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        PipelineNamespace::install(PipelineNamespaceId(id));
    });
    ONCE.with(|()| {});
    PipelineId::new()
}

fn page(url: &str) -> Page {
    let origin = ServoUrl::parse(url).unwrap().origin();
    Page {
        place: FramePlace::of_page(&origin, None),
        origin,
        id: new_id(),
    }
}

fn frame(url: &str, tab: &str) -> Page {
    let mut page = page(url);
    let tab = ServoUrl::parse(tab).unwrap().origin();
    let tab = FramePlace::of_page(&tab, None);
    page.place = FramePlace::of_page(&page.origin, Some(&tab));
    page
}

impl Browser {
    fn new(folder: Option<&Path>) -> Self {
        Self::with(folder, LIMITS)
    }

    fn with(folder: Option<&Path>, limits: Limits) -> Self {
        let client_storage: ClientStorageThreadHandle =
            ClientStorageThreadFactory::new(folder.map(PathBuf::from), false);
        Self {
            caches: start(client_storage.clone(), limits),
            client_storage,
        }
    }

    fn ask(&self, page: &Page, operation: Do) -> GenericReceiver<CacheAnswer> {
        let (callback, receiver) = GenericCallback::new_blocking().unwrap();
        self.caches
            .send(CacheStorageThreadMessage::Operation {
                origin: page.origin.clone(),
                place: page.place.clone(),
                client: page.id,
                number: 7,
                operation,
                callback,
            })
            .unwrap();
        receiver
    }

    fn run(&self, page: &Page, operation: Do) -> Result_ {
        let answer = self.ask(page, operation);
        let Ok(answer) = answer.try_recv_timeout(Duration::from_secs(60)) else {
            panic!("no answer");
        };
        assert_eq!(answer.number, 7);
        answer.result
    }

    fn open(&self, page: &Page, name: &str) -> CacheId {
        match self.run(page, Do::Open(name.into())) {
            Ok(CacheResult::Opened(cache)) => cache,
            other => panic!("{other:?}"),
        }
    }

    fn names(&self, page: &Page) -> Vec<String> {
        match self.run(page, Do::CacheNames) {
            Ok(CacheResult::Names(names)) => names,
            other => panic!("{other:?}"),
        }
    }

    fn put(&self, page: &Page, cache: CacheId, entries: &[(&str, &str)]) {
        let entries = entries.iter().map(|(url, body)| (request(url), response(body)));
        let result = self.run(page, Do::Put(cache, entries.collect()));
        assert!(matches!(result, Ok(CacheResult::Done)), "{result:?}");
    }

    fn match_(&self, page: &Page, cache: CacheId, request: WireRequest) -> Option<String> {
        body_of(self.run(page, Do::Match(cache, Box::new(request), EXACT)))
    }

    fn urls(&self, page: &Page, cache: CacheId) -> Vec<String> {
        match self.run(page, Do::Keys(cache, None, EXACT)) {
            Ok(CacheResult::Requests(all)) => {
                all.iter().map(|request| request.url.path().to_owned()).collect()
            },
            other => panic!("{other:?}"),
        }
    }

    fn client_gone(&self, page: &Page) {
        let message = CacheStorageThreadMessage::ClientGone(page.id);
        self.caches.send(message).unwrap();
    }

    fn forget(&self, sites: Sites) -> bool {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.caches
            .send(CacheStorageThreadMessage::Forget(sender, sites))
            .unwrap();
        receiver.recv().unwrap()
    }

    fn origins(&self) -> Vec<(String, u64)> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.client_storage
            .send(ClientStorageThreadMessage::ListOrigins(sender))
            .unwrap();
        receiver.recv().unwrap()
    }

    fn close(self) {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.caches
            .send(CacheStorageThreadMessage::Exit(sender))
            .unwrap();
        receiver.recv().unwrap();
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.client_storage
            .send(ClientStorageThreadMessage::Exit(sender))
            .unwrap();
        receiver.recv().unwrap();
    }
}

fn request(url: &str) -> WireRequest {
    WireRequest {
        method: "GET".into(),
        url: ServoUrl::parse(url).unwrap(),
        headers: WireHeaders::default(),
        mode: RequestMode::CorsMode,
        credentials: CredentialsMode::Include,
        cache: CacheMode::Reload,
        redirect: RedirectMode::Error,
        referrer: Some(ServoUrl::parse("https://a.test/from").unwrap()),
        referrer_policy: ReferrerPolicy::StrictOrigin,
        integrity: "sha256-abc".into(),
        keep_alive: true,
        destination: Destination::Image,
        body: None,
    }
}

fn with_header(mut request: WireRequest, name: &str, value: &str) -> WireRequest {
    request.headers.0.push((name.into(), value.into()));
    request
}

fn response(body: &str) -> WireResponse {
    WireResponse {
        kind: WireKind::Basic,
        url_list: vec![ServoUrl::parse("https://a.test/final").unwrap()],
        status: 201,
        status_text: b"Made".to_vec(),
        headers: WireHeaders(vec![("x-a".into(), b"1".to_vec())]),
        body: WireBody::Bytes(WireBytes::new(body.into())),
        held: None,
    }
}

fn varying(body: &str, names: &str) -> WireResponse {
    let mut response = response(body);
    response.headers.0.push(("Vary".into(), names.into()));
    response
}

fn responses(result: Result_) -> Vec<WireResponse> {
    match result {
        Ok(CacheResult::Responses(responses)) => responses,
        other => panic!("{other:?}"),
    }
}

fn body(response: WireResponse) -> Vec<u8> {
    match response.body {
        WireBody::Bytes(bytes) => bytes.into_vec(),
        WireBody::None => panic!("no body"),
    }
}

fn body_of(result: Result_) -> Option<String> {
    let mut found = responses(result);
    assert!(found.len() < 2);
    found.pop().map(|found| String::from_utf8(body(found)).unwrap())
}

fn is_true(result: Result_) -> bool {
    match result {
        Ok(CacheResult::Bool(result)) => result,
        other => panic!("{other:?}"),
    }
}

/// An answer that the page may not read, and the one in it.
fn opaque(url: &str, body: ResponseBody) -> Response {
    let timing = ResourceFetchTiming::new(ResourceTimingType::Resource);
    let mut real = Response::new(ServoUrl::parse(url).unwrap(), timing);
    real.url_list = vec![ServoUrl::parse(url).unwrap()];
    real.status = HttpStatus::new_raw(203, b"Secret".to_vec());
    real.headers = WireHeaders(vec![
        ("x-secret".into(), b"2".to_vec()),
        ("set-cookie".into(), b"a=b".to_vec()),
    ])
    .to_map();
    *real.body.lock() = body;
    real.to_filtered(ResponseType::Opaque)
}

fn opaque_wire(id: Option<HeldId>) -> WireResponse {
    WireResponse {
        kind: WireKind::Opaque,
        url_list: Vec::new(),
        status: 0,
        status_text: Vec::new(),
        headers: WireHeaders::default(),
        body: WireBody::None,
        held: id,
    }
}

#[test]
fn names() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    assert!(browser.names(&page).is_empty());
    assert!(!is_true(browser.run(&page, Do::Has("z".into()))));
    assert!(!is_true(browser.run(&page, Do::DeleteCache("z".into()))));
    // Asking makes nothing.
    assert!(browser.origins().is_empty());
    let z = browser.open(&page, "z");
    browser.open(&page, "");
    browser.open(&page, "a");
    assert_eq!(browser.open(&page, "z"), z);
    assert_eq!(browser.names(&page), ["z", "", "a"]);
    assert!(is_true(browser.run(&page, Do::Has("".into()))));
    assert!(is_true(browser.run(&page, Do::DeleteCache("z".into()))));
    browser.open(&page, "z");
    assert_eq!(browser.names(&page), ["", "a", "z"]);
}

#[test]
fn everything_survives_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let page = page("https://a.test");
    // More than one part, and not a multiple of it.
    let long: String = (0..100_000).map(|number| format!("{number} ")).collect();
    let browser = Browser::new(Some(folder.path()));
    let cache = browser.open(&page, "one");
    browser.open(&page, "two");
    let first = with_header(request("https://a.test/1?q#f"), "x-b", "3");
    let mut empty = response("");
    empty.body = WireBody::None;
    let entries = vec![
        (first.clone(), response(&long)),
        (request("https://a.test/2"), empty),
        (request("https://a.test/3"), response("")),
    ];
    browser.run(&page, Do::Put(cache, entries)).unwrap();
    browser.close();

    let browser = Browser::new(Some(folder.path()));
    assert_eq!(browser.names(&page), ["one", "two"]);
    let cache = browser.open(&page, "one");
    let mut found = responses(browser.run(&page, Do::MatchAll(cache, None, EXACT)));
    assert_eq!(found.len(), 3);
    assert!(body(found.pop().unwrap()).is_empty());
    assert!(matches!(found.pop().unwrap().body, WireBody::None));
    let found = found.pop().unwrap();
    assert_eq!(found.kind, WireKind::Basic);
    assert_eq!((found.status, &*found.status_text), (201, &b"Made"[..]));
    assert_eq!(found.url_list[0].as_str(), "https://a.test/final");
    assert_eq!(found.headers.get("x-a"), Some(&b"1"[..]));
    assert!(body(found) == long.as_bytes());
    let Ok(CacheResult::Requests(requests)) = browser.run(&page, Do::Keys(cache, None, EXACT))
    else {
        panic!();
    };
    assert_eq!(format!("{:?}", requests[0]), format!("{first:?}"));
    browser.close();
}

#[test]
fn matching() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    browser.put(&page, cache, &[
        ("https://a.test/?a#1", "a"),
        ("https://a.test/?b", "b"),
        ("https://a.test/", "none"),
        ("https://a.test/?", "empty"),
    ]);
    let find = |url: &str| browser.match_(&page, cache, request(url));
    assert_eq!(find("https://a.test/?a").as_deref(), Some("a"));
    assert_eq!(find("https://a.test/?a#other").as_deref(), Some("a"));
    assert_eq!(find("https://a.test/").as_deref(), Some("none"));
    assert_eq!(find("https://a.test/?").as_deref(), Some("empty"));
    assert_eq!(find("https://a.test/?c"), None);
    assert_eq!(find("https://a.test/x"), None);

    let any_search = CacheQuery {
        ignore_search: true,
        ..EXACT
    };
    let wanted = || Box::new(request("https://a.test/?c"));
    let found = browser.run(&page, Do::Match(cache, wanted(), any_search));
    assert_eq!(body_of(found).as_deref(), Some("a"));
    let found = browser.run(&page, Do::MatchAll(cache, Some(wanted()), any_search));
    let found: Vec<_> = responses(found).into_iter().map(body).collect();
    assert_eq!(found, [&b"a"[..], b"b", b"none", b"empty"]);

    let mut head = request("https://a.test/");
    head.method = "HEAD".into();
    assert_eq!(browser.match_(&page, cache, head.clone()), None);
    assert!(!is_true(browser.run(&page, Do::Delete(cache, Box::new(head.clone()), EXACT))));
    let any_method = CacheQuery {
        ignore_method: true,
        ..EXACT
    };
    let found = browser.run(&page, Do::Match(cache, Box::new(head), any_method));
    assert_eq!(body_of(found).as_deref(), Some("none"));

    // Replaced, so it is the last one now.
    browser.put(&page, cache, &[("https://a.test/?a#2", "new")]);
    let all = responses(browser.run(&page, Do::MatchAll(cache, None, EXACT)));
    let all: Vec<_> = all.into_iter().map(body).collect();
    assert_eq!(all, [&b"b"[..], b"none", b"empty", b"new"]);

    let other = browser.open(&page, "b");
    browser.put(&page, other, &[("https://a.test/only", "only")]);
    let only = || Box::new(request("https://a.test/only"));
    let found = browser.run(&page, Do::MatchAny(None, only(), EXACT));
    assert_eq!(body_of(found).as_deref(), Some("only"));
    for name in ["a", "missing"] {
        let found = browser.run(&page, Do::MatchAny(Some(name.into()), only(), EXACT));
        assert_eq!(body_of(found), None);
    }
    assert!(is_true(browser.run(&page, Do::Delete(cache, wanted(), any_search))));
    assert!(browser.urls(&page, cache).is_empty());
}

#[test]
fn vary() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let url = "https://a.test/";
    let english = || with_header(request(url), "Accept-Language", "en");
    let german = || with_header(request(url), "accept-language", "de");
    let vary = "Cookie, Accept-Language";
    let entries = vec![(english(), varying("en", vary)), (german(), varying("de", vary))];
    browser.run(&page, Do::Put(cache, entries)).unwrap();
    assert_eq!(browser.match_(&page, cache, english()).as_deref(), Some("en"));
    assert_eq!(browser.match_(&page, cache, german()).as_deref(), Some("de"));
    assert_eq!(browser.match_(&page, cache, request(url)), None);
    let two = with_header(german(), "Accept-Language", "en");
    assert_eq!(browser.match_(&page, cache, two), None);
    let any = CacheQuery {
        ignore_vary: true,
        ..EXACT
    };
    let found = browser.run(&page, Do::Match(cache, Box::new(request(url)), any));
    assert_eq!(body_of(found).as_deref(), Some("en"));
    let all = Do::Put(cache, vec![(english(), varying("", "*"))]);
    assert_eq!(browser.run(&page, all).unwrap_err(), CacheError::Failed);
}

#[test]
fn all_or_nothing() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    browser.put(&page, cache, &[("https://a.test/1", "old")]);
    let entry = |url: &str, body: &str| (request(url), response(body));
    let same = vec![
        entry("https://a.test/1", "new"),
        entry("https://a.test/2", "a"),
        entry("https://a.test/2#x", "b"),
    ];
    let result = browser.run(&page, Do::Put(cache, same));
    assert_eq!(result.unwrap_err(), CacheError::Duplicate);
    let mut post = request("https://a.test/3");
    post.method = "POST".into();
    let mut partial = response("");
    partial.status = 206;
    let mut strange = response("");
    strange.status = 9;
    for bad in [
        (post, response("")),
        entry("data:,a", ""),
        (request("https://a.test/3"), partial),
        (request("https://a.test/3"), strange),
    ] {
        let entries = vec![entry("https://a.test/1", "new"), bad];
        let result = browser.run(&page, Do::Put(cache, entries));
        assert_eq!(result.unwrap_err(), CacheError::Failed);
    }
    assert_eq!(browser.urls(&page, cache), ["/1"]);
    let found = browser.match_(&page, cache, request("https://a.test/1"));
    assert_eq!(found.as_deref(), Some("old"));
}

#[test]
fn deleted_caches_go_on_for_who_has_them_open() {
    let folder = tempfile::tempdir().unwrap();
    let browser = Browser::new(Some(folder.path()));
    let (page, mut other) = (page("https://a.test"), page("https://a.test"));
    other.id = new_id();
    let cache = browser.open(&page, "a");
    browser.put(&page, cache, &[("https://a.test/1", "1")]);
    assert!(is_true(browser.run(&other, Do::DeleteCache("a".into()))));
    assert!(browser.names(&page).is_empty());
    browser.put(&page, cache, &[("https://a.test/2", "2")]);
    assert_eq!(browser.urls(&page, cache), ["/1", "/2"]);
    let new = browser.open(&other, "a");
    assert_ne!(new, cache);
    assert!(browser.urls(&other, new).is_empty());
    // It goes with the page.
    browser.client_gone(&page);
    let result = browser.run(&other, Do::Keys(cache, None, EXACT));
    assert_eq!(result.unwrap_err(), CacheError::Failed);
    // The thread ends with the last page, and another one takes over.
    browser.client_gone(&other);
    assert_eq!(browser.names(&page), ["a"]);
    browser.close();
}

#[test]
fn quota() {
    let quota = 1 << 20;
    let limits = Limits { quota, ..LIMITS };
    let browser = Browser::with(None, limits);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let half = "x".repeat(600_000);
    // Replacing does not add up.
    for _ in 0..5 {
        browser.put(&page, cache, &[("https://a.test/1", &half)]);
    }
    let entries = vec![(request("https://a.test/2"), response(&half))];
    let result = browser.run(&page, Do::Put(cache, entries.clone()));
    assert_eq!(result.unwrap_err(), CacheError::QuotaExceeded);
    assert_eq!(browser.urls(&page, cache), ["/1"]);
    let first = Box::new(request("https://a.test/1"));
    assert!(is_true(browser.run(&page, Do::Delete(cache, first, EXACT))));
    browser.run(&page, Do::Put(cache, entries)).unwrap();
    // Names count too.
    let result = browser.run(&page, Do::Open("n".repeat(600_000)));
    assert_eq!(result.unwrap_err(), CacheError::QuotaExceeded);
    // Another site has its own.
    let other = self::page("https://b.test");
    let cache = browser.open(&other, "a");
    browser.put(&other, cache, &[("https://a.test/1", &half)]);
}

#[test]
fn nothing_is_left_over() {
    let folder = tempfile::tempdir().unwrap();
    let file = super::CacheFile::open(folder.path()).unwrap();
    let cache = file.open_cache("a", u64::MAX).unwrap();
    let entry = |url: &str| super::new_entry(request(url), response("abc")).unwrap();
    let entries = vec![entry("https://a.test/1"), entry("https://a.test/2")];
    file.put(cache, entries, u64::MAX).unwrap();
    assert!(file.size().unwrap() > 6);
    file.delete_cache("a").unwrap();
    file.purge(|_| false).unwrap();
    assert_eq!(file.size().unwrap(), 0);
    assert!(file.caches().unwrap().is_empty());
    file.close();
}

#[test]
fn opaque_answers_stay_here() {
    let folder = tempfile::tempdir().unwrap();
    let mut browser = Browser::new(Some(folder.path()));
    let page = page("https://a.test");
    let mut cache = browser.open(&page, "a");
    let url = "https://b.test/secret";
    let id = hold(page.id, opaque(url, ResponseBody::Done(b"hidden".to_vec())));
    assert!(id.is_some());
    let entries = vec![(request("https://b.test/"), opaque_wire(id))];
    browser.run(&page, Do::Put(cache, entries)).unwrap();
    let_go_all_of(page.id);
    for restart in [false, true] {
        if restart {
            browser.close();
            browser = Browser::new(Some(folder.path()));
            cache = browser.open(&page, "a");
        }
        let wanted = Box::new(request("https://b.test/"));
        let found = responses(browser.run(&page, Do::Match(cache, wanted, EXACT)));
        let bytes = postcard::to_stdvec(&found).unwrap();
        for secret in ["hidden", "secret", "Secret", "b.test"] {
            let mut parts = bytes.windows(secret.len());
            assert!(!parts.any(|part| part == secret.as_bytes()), "{secret}");
        }
        let [found] = &found[..] else { panic!() };
        assert_eq!((found.kind, found.status), (WireKind::Opaque, 0));
        let real = held(found.held.unwrap()).unwrap();
        assert_eq!(real.response_type, ResponseType::Opaque);
        assert!(real.url().is_none() && real.headers.is_empty());
        let real = real.actual_response();
        assert_eq!(real.url_list[0].as_str(), url);
        assert_eq!(real.status, HttpStatus::new_raw(203, b"Secret".to_vec()));
        assert_eq!(real.headers["x-secret"], "2");
        assert!(!real.headers.contains_key("set-cookie"));
        assert_eq!(*real.body.lock(), ResponseBody::Done(b"hidden".to_vec()));
    }
    browser.close();
}

/// A page could otherwise find out about headers and the status that it may not read.
#[test]
fn opaque_answers_are_stored_whatever_they_say() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let url = "https://b.test/";
    for (vary, status) in [("*", 200), ("Cookie", 206)] {
        let mut answer = opaque(url, ResponseBody::Done(vec![1]));
        let real = answer.internal_response.as_mut().unwrap();
        real.status = HttpStatus::new_raw(status, Vec::new());
        real.headers.insert("vary", vary.parse().unwrap());
        let id = hold(page.id, answer);
        let entries = vec![(with_header(request(url), "Cookie", "a"), opaque_wire(id))];
        browser.run(&page, Do::Put(cache, entries)).unwrap();
        for other in [request(url), with_header(request(url), "Cookie", "b")] {
            let found = browser.run(&page, Do::Match(cache, Box::new(other), EXACT));
            assert_eq!(responses(found).len(), 1, "{vary}");
        }
        assert_eq!(browser.urls(&page, cache).len(), 1);
    }
}

#[test]
fn pages_cannot_make_opaque_answers() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let mut lie = response("mine");
    lie.kind = WireKind::Opaque;
    let made_up = HeldId(uuid::Uuid::new_v4());
    for bad in [lie, opaque_wire(None), opaque_wire(Some(made_up))] {
        let entries = vec![(request("https://b.test/"), bad)];
        let result = browser.run(&page, Do::Put(cache, entries));
        assert_eq!(result.unwrap_err(), CacheError::Failed);
    }
    // A real one is what it is, whatever the page says about it.
    let id = hold(page.id, opaque("https://b.test/", ResponseBody::Done(vec![1])));
    let mut lie = opaque_wire(id);
    lie.kind = WireKind::OpaqueRedirect;
    lie.body = WireBody::Bytes(WireBytes::Small(vec![9]));
    let entries = vec![(request("https://b.test/"), lie)];
    browser.run(&page, Do::Put(cache, entries)).unwrap();
    let wanted = Box::new(request("https://b.test/"));
    let found = responses(browser.run(&page, Do::Match(cache, wanted, EXACT)));
    assert_eq!(found[0].kind, WireKind::Opaque);
    let real = held(found[0].held.unwrap()).unwrap();
    assert_eq!(*real.actual_response().body.lock(), ResponseBody::Done(vec![1]));
}

#[test]
fn waits_for_bodies_without_keeping_others_waiting() {
    let patience = Duration::from_millis(400);
    let browser = Browser::with(None, Limits { patience, ..LIMITS });
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let put = |url: &str| {
        let response = opaque(url, ResponseBody::Receiving(vec![1]));
        let id = hold(page.id, response.clone());
        let entries = vec![(request(url), opaque_wire(id))];
        (response, browser.ask(&page, Do::Put(cache, entries)))
    };
    let (response, answer) = put("https://b.test/1");
    // The same page can go on too.
    browser.put(&page, cache, &[("https://a.test/", "a")]);
    let other = self::page("https://c.test");
    browser.open(&other, "a");
    assert!(answer.try_recv().is_err());
    *response.actual_response().body.lock() = ResponseBody::Done(vec![1, 2]);
    assert!(answer.recv().unwrap().result.is_ok());
    assert_eq!(browser.urls(&page, cache), ["/", "/1"]);
    // One that never ends, and one that is cancelled.
    let (_response, answer) = put("https://b.test/2");
    assert_eq!(answer.recv().unwrap().result.unwrap_err(), CacheError::Failed);
    let (response, answer) = put("https://b.test/3");
    let real = response.actual_response();
    real.aborted.store(true, std::sync::atomic::Ordering::Release);
    *real.body.lock() = ResponseBody::Done(vec![]);
    assert_eq!(answer.recv().unwrap().result.unwrap_err(), CacheError::Failed);
    assert_eq!(browser.urls(&page, cache), ["/", "/1"]);
}

#[test]
fn sizes_of_opaque_answers_are_hidden() {
    let folder = tempfile::tempdir().unwrap();
    let browser = Browser::new(Some(folder.path()));
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let estimate = || {
        let (callback, receiver) = GenericCallback::new_blocking().unwrap();
        browser
            .client_storage
            .estimate(page.origin.clone(), callback)
            .unwrap();
        receiver.recv().unwrap().unwrap().0
    };
    let mut differences = Vec::new();
    for number in 0..4 {
        let url = format!("https://b.test/{number}");
        let id = hold(page.id, opaque(&url, ResponseBody::Done(vec![1; 10])));
        let before = estimate();
        let entries = vec![(request(&url), opaque_wire(id))];
        browser.run(&page, Do::Put(cache, entries)).unwrap();
        differences.push(estimate() - before);
    }
    let first = differences[0];
    assert!(differences.iter().any(|other| other.abs_diff(first) > 10_000));
    // The settings say what is true.
    assert!(browser.origins()[0].1 < estimate());
    browser.close();
}

#[test]
fn forgetting_sites() {
    let folder = tempfile::tempdir().unwrap();
    let browser = Browser::new(Some(folder.path()));
    let a = page("https://www.a.test");
    let b = page("https://b.test");
    let b_in_a = frame("https://b.test", "https://a.test");
    let b_in_c = frame("https://b.test", "https://c.test");
    let all = [&a, &b, &b_in_a, &b_in_c];
    let fill = || {
        for (number, page) in all.iter().enumerate() {
            let cache = browser.open(page, &number.to_string());
            browser.put(page, cache, &[("https://a.test/", "x")]);
        }
    };
    let left = || all.map(|page| browser.names(page).len());
    let files = || count_files(folder.path());
    fill();
    assert_eq!(files(), 4);
    let mut origins = browser.origins();
    origins.sort();
    assert_eq!(origins.len(), 2);
    assert!(origins[0].0 == "https://b.test" && origins[0].1 > 0);
    let old = browser.open(&a, "0");
    // Not those that are not meant.
    assert!(browser.forget(Sites::Named(vec!["d.test".into()])));
    assert_eq!(left(), [1, 1, 1, 1]);
    assert!(browser.forget(Sites::Named(vec!["a.test".into()])));
    assert_eq!(files(), 2);
    assert_eq!(left(), [0, 1, 0, 1]);
    // A page that is still open cannot go on with the old one, or get another one instead.
    let result = browser.run(&a, Do::Keys(old, None, EXACT));
    assert_eq!(result.unwrap_err(), CacheError::Failed);
    browser.open(&a, "new");
    let result = browser.run(&a, Do::Keys(old, None, EXACT));
    assert_eq!(result.unwrap_err(), CacheError::Failed);
    // A site that clears its own storage, which is not that of others in its frames.
    fill();
    assert!(browser.forget(Sites::Origins(vec!["https://c.test".into()])));
    assert_eq!(files(), 4);
    assert!(browser.forget(Sites::Origins(vec!["https://b.test".into()])));
    assert_eq!(files(), 1);
    fill();
    assert!(browser.forget(Sites::All));
    assert_eq!(files(), 0);
    assert!(browser.origins().is_empty());
    browser.close();
}

fn all_files(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(all_files(&path));
        } else if path.file_name().unwrap() == "caches.redb" {
            found.push(path);
        }
    }
    found
}

fn count_files(folder: &Path) -> usize {
    all_files(folder).len()
}

#[test]
fn places_without_a_key_have_none() {
    let browser = Browser::new(None);
    let mut nowhere = page("https://a.test");
    nowhere.place = FramePlace {
        top: ImmutableOrigin::new_opaque(),
        is_foreign: true,
    };
    for page in [nowhere, page("data:,a"), page("file:///a")] {
        let result = browser.run(&page, Do::Open("a".into()));
        assert_eq!(result.unwrap_err(), CacheError::Failed);
    }
}

#[test]
fn damaged_files_give_errors() {
    let page = page("https://a.test");
    // Where the damage is decides who notices it: redb when it opens the file or later, or we.
    for start in (0..40).map(|number| number * 16 * 1024).chain([100]) {
        let folder = tempfile::tempdir().unwrap();
        let browser = Browser::new(Some(folder.path()));
        let cache = browser.open(&page, "a");
        let long = "y".repeat(300_000);
        for number in 0..5 {
            let url = format!("https://a.test/{number}");
            browser.put(&page, cache, &[(&url, &long)]);
        }
        browser.close();
        let path = all_files(folder.path()).pop().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        for byte in bytes.iter_mut().skip(start).take(9_000) {
            *byte = byte.wrapping_mul(31).wrapping_add(77);
        }
        std::fs::write(&path, bytes).unwrap();
        let browser = Browser::new(Some(folder.path()));
        // Any answer will do, but there has to be one.
        let _ = browser.run(&page, Do::CacheNames);
        if let Ok(CacheResult::Opened(cache)) = browser.run(&page, Do::Open("a".into())) {
            let _ = browser.run(&page, Do::MatchAll(cache, None, EXACT));
            let entries = vec![(request("https://a.test/1"), response("z"))];
            let _ = browser.run(&page, Do::Put(cache, entries));
            let _ = browser.run(&page, Do::DeleteCache("a".into()));
        }
        assert!(browser.forget(Sites::All));
        browser.close();
    }
}

#[test]
fn files_that_cannot_be_opened_give_errors() {
    let folder = tempfile::tempdir().unwrap();
    let page = page("https://a.test");
    let browser = Browser::new(Some(folder.path()));
    browser.open(&page, "a");
    browser.close();
    let path = all_files(folder.path()).pop().unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let browser = Browser::new(Some(folder.path()));
    let started = Instant::now();
    for _ in 0..100 {
        let result = browser.run(&page, Do::Open("a".into()));
        assert_eq!(result.unwrap_err(), CacheError::Failed);
    }
    // It does not wait for the file each time.
    assert!(started.elapsed() < Duration::from_secs(5));
    // Others are not concerned.
    browser.open(&self::page("https://b.test"), "a");
    browser.close();
}

#[test]
fn many_large_bodies_fit_into_one_answer() {
    let browser = Browser::new(None);
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let long = "z".repeat(70_000);
    for number in 0..100 {
        let url = format!("https://a.test/{number}");
        browser.put(&page, cache, &[(&url, &long)]);
    }
    let all = responses(browser.run(&page, Do::MatchAll(cache, None, EXACT)));
    assert_eq!(all.len(), 100);
    let is_large =
        |all: &&WireResponse| matches!(all.body, WireBody::Bytes(WireBytes::Large(_)));
    assert_eq!(all.iter().filter(is_large).count(), 32);
    assert!(all.into_iter().all(|all| body(all) == long.as_bytes()));
}

/// Prints how long it takes: `cargo test -p servo-storage -- --nocapture speed`.
#[test]
fn speed() {
    let folder = tempfile::tempdir().unwrap();
    let browser = Browser::new(Some(folder.path()));
    let page = page("https://a.test");
    let cache = browser.open(&page, "a");
    let mut last = Instant::now();
    let mut say = |what: &str| {
        println!("{what}: {:?}", last.elapsed());
        last = Instant::now();
    };
    let url = |number: usize| format!("https://a.test/file?v={number}");
    let body = "b".repeat(2_000);
    for number in 0..2_000 {
        browser.put(&page, cache, &[(&url(number), &body)]);
    }
    say("2,000 puts");
    let entries = (0..2_000).map(|number| {
        let url = format!("https://a.test/other/{number}");
        (request(&url), response(&body))
    });
    browser.run(&page, Do::Put(cache, entries.collect())).unwrap();
    say("one put of 2,000");
    for number in 0..2_000 {
        assert!(browser.match_(&page, cache, request(&url(number))).is_some());
    }
    say("2,000 matches");
    assert_eq!(browser.urls(&page, cache).len(), 4_000);
    say("keys of 4,000");
    let all = responses(browser.run(&page, Do::MatchAll(cache, None, EXACT)));
    assert_eq!(all.len(), 4_000);
    say("matchAll of 4,000");
    let large = "c".repeat(50 << 20);
    browser.put(&page, cache, &[("https://a.test/large", &large)]);
    say("put of 50 MB");
    let found = browser.match_(&page, cache, request("https://a.test/large"));
    assert!(found.unwrap() == large);
    say("match of 50 MB");
    browser.put(&page, cache, &[("https://a.test/large", "small")]);
    say("replacing 50 MB");
    browser.run(&page, Do::DeleteCache("a".into())).unwrap();
    browser.client_gone(&page);
    assert!(browser.names(&page).is_empty());
    say("deleting the cache");
    browser.close();
    say("closing");
}
