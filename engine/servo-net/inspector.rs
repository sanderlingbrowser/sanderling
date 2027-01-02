/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: tells the developer tools what the tabs they watch ask the network for.
//!
//! This sits where requests are made, in the browser's process. What reads the answers of servers
//! is another process (`apart.rs`), which only counts how many bytes have come, if asked to. While
//! no tab is watched, a request pays for one look at [`IS_ON`] at each step, and nothing is kept.
//!
//! It only listens, and has nothing to do with the embedder's `RequestFilter`: what is told here is
//! what is left after that has changed it.
//!
//! Some files are asked for twice, as the parser sees ahead what the page will need. Those are one
//! request here, if only one of them goes to the network. The page behind a link that is fetched
//! early is a request of its own, as nobody has opened it yet. If somebody does, that page says
//! that it comes from there.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, Version, header};
use net_traits::NetworkError;
use net_traits::request::{
    CacheMode, Destination, Initiator, InternalRequest, ParserMetadata, Referrer, Request,
    RequestId, RequestMode,
};
use net_traits::response::{CacheState, Response};
use servo_base::id::{BrowsingContextId, PipelineId, WebViewId};
use servo_url::ServoUrl;
use tungstenite::Message;

use crate::fetch::methods::redirect_of_page;
use crate::http_cache::is_early_request;
use crate::request_filter::BLOCKED;

/// The bodies of answers: how much of one is kept, and of all together.
const LARGEST_BODY: usize = 10 * 1024 * 1024;
const MOST_BODIES: usize = 64 * 1024 * 1024;
/// The same for what pages send.
const LARGEST_POST: usize = 1024 * 1024;
const MOST_POSTS: usize = 8 * 1024 * 1024;
/// What a WebSocket says at once is cut off after this.
const LONGEST_WORDS: usize = 64 * 1024;
const LONGEST_URL: usize = 64 * 1024;
/// Such an address has the whole file in it.
const LONGEST_DATA_URL: usize = 1024;
/// Of all headers of one message.
const LONGEST_HEADERS: usize = 256 * 1024;
/// How much news waits for the embedder. The oldest is dropped then.
const MOST_NEWS: usize = 32 * 1024 * 1024;
/// How many requests can be on their way. The others are not told about.
const MOST_RECORDS: usize = 20_000;
/// How many files are remembered for which another request may come.
const MOST_PAIRS: usize = 2000;
const PAIR_LIMIT: Duration = Duration::from_secs(30);
const MOST_PAGES: usize = 500;

/// While this is false, it is all that a request looks at.
static IS_ON: AtomicBool = AtomicBool::new(false);

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
fn is_on() -> bool {
    IS_ON.load(Ordering::Relaxed)
}

/// Seconds since some moment, for all times in here.
fn now() -> f64 {
    START.elapsed().as_secs_f64()
}

pub type Headers = Vec<(String, String)>;

/// What has happened to a request.
#[derive(Clone, Debug)]
pub struct News {
    pub tab: WebViewId,
    /// The same for all addresses that a request goes to one after the other.
    pub request: Arc<str>,
    /// In seconds. Only the difference between two times means something.
    pub time: f64,
    pub what: What,
}

#[derive(Clone, Debug)]
pub enum What {
    /// Also after each redirect.
    Asked(Box<Asked>),
    /// The headers have gone to the server like this.
    Sent(Headers),
    Answered(Box<Answered>),
    Finished(Sizes),
    Failed(Failed),
    /// Of a WebSocket.
    Said(Words),
    /// The WebSocket is closed.
    Closed,
}

/// What a request is for, with the names of Chrome's protocol.
pub type Kind = &'static str;

pub const DOCUMENT: Kind = "Document";
pub const WEB_SOCKET: Kind = "WebSocket";

#[derive(Clone, Debug)]
pub struct Asked {
    pub url: String,
    pub method: String,
    /// Before the network adds its own.
    pub headers: Headers,
    pub has_body: bool,
    pub kind: Kind,
    /// The document that this is for.
    pub page: Option<PipelineId>,
    /// The frame, if this is for the page of the whole tab.
    pub frame: Option<String>,
    /// The request that the document came with, and its address.
    pub loader: Arc<str>,
    pub document_url: String,
    pub initiator: &'static str,
    /// Since 1970, in seconds.
    pub wall_time: f64,
    /// The answer that has sent the request here.
    pub redirect: Option<Box<Answered>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Network,
    Cache,
    /// The server has said that what is in the cache is still good.
    Validated,
    /// The page was fetched before it was opened.
    Early,
}

#[derive(Clone, Debug)]
pub struct Answered {
    pub url: String,
    pub kind: Kind,
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    pub mime_type: String,
    pub charset: String,
    pub source: Source,
    pub protocol: Option<&'static str>,
    pub is_encrypted: bool,
    pub times: Times,
    /// It goes to a file, and the page stays as it was.
    pub is_download: bool,
}

/// All that the engine knows. Looking up the name of a server and connecting to it are not among it:
/// connections are made by another part, and are for all requests to a site.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Times {
    pub asked: f64,
    /// When the request was given to a connection, if it needed one.
    pub sent: Option<f64>,
    /// When the headers of the answer were there.
    pub answered: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sizes {
    /// What came over the network, about: with the headers, but before HTTP/2 packs those.
    pub transferred: u64,
    /// Of the body, after unpacking.
    pub decoded: u64,
}

#[derive(Clone, Debug)]
pub struct Failed {
    pub kind: Kind,
    pub reason: String,
    /// Who did not allow it, with the names of Chrome's protocol.
    pub blocked: Option<&'static str>,
    pub is_cancelled: bool,
}

#[derive(Clone, Debug)]
pub struct Words {
    pub is_from_page: bool,
    pub is_text: bool,
    pub bytes: Vec<u8>,
    /// Before it was cut off.
    pub length: usize,
}

/// Wakes up the embedder, which then calls [`take`]. Called on the network's threads.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

struct Record {
    tab: WebViewId,
    name: Arc<str>,
    kind: Kind,
    url: String,
    times: Times,
    protocol: Option<&'static str>,
    meter: Meter,
    /// The size of the headers of the last answer from the network.
    head: u64,
    decoded: u64,
    /// The answer that sends this elsewhere, until the request goes there.
    redirect: Option<(ServoUrl, Box<Answered>)>,
    /// Not told yet, as another request for the same file is there already.
    is_secret: Option<Box<Asked>>,
    /// Whether nobody has opened this page yet.
    is_early_page: bool,
    /// What is said in a WebSocket before it was told that the server has answered. `None` after that.
    before_answer: Option<Vec<What>>,
}

/// A file that was asked for ahead, or by the page itself. The other may still come.
struct Pair {
    page: PipelineId,
    url: ServoUrl,
    is_early: bool,
    since: Instant,
}

struct Loader {
    page: PipelineId,
    name: Arc<str>,
    url: String,
}

/// The last page that was fetched early for a tab.
struct EarlyPage {
    url: String,
    sent: Headers,
}

#[derive(Default)]
struct State {
    tabs: HashSet<WebViewId>,
    without_cache: HashSet<WebViewId>,
    wake: Option<Wake>,
    news: VecDeque<(usize, News)>,
    news_size: usize,
    /// Whether the embedder has been woken since it came for the last time.
    has_woken: bool,
    records: HashMap<RequestId, Record>,
    pairs: VecDeque<Pair>,
    loaders: VecDeque<Loader>,
    early_pages: HashMap<WebViewId, EarlyPage>,
    bodies: Bodies,
    posts: Bodies,
}

// For the embedder.

/// Tells about the requests of a tab from now on.
pub fn watch(tab: WebViewId, wake: Wake) {
    let mut state = state();
    state.wake = Some(wake);
    state.tabs.insert(tab);
    if state.bodies.largest == 0 {
        state.bodies = Bodies::new(LARGEST_BODY, MOST_BODIES);
        state.posts = Bodies::new(LARGEST_POST, MOST_POSTS);
    }
    IS_ON.store(true, Ordering::Relaxed);
}

/// Stops that, and forgets all that was kept of the tab.
pub fn unwatch(tab: WebViewId) {
    let mut state = state();
    state.tabs.remove(&tab);
    state.without_cache.remove(&tab);
    if state.tabs.is_empty() {
        IS_ON.store(false, Ordering::Relaxed);
        *state = State::default();
        return;
    }
    state.early_pages.remove(&tab);
    state.records.retain(|_, record| record.tab != tab);
    state.news.retain(|(_, news)| news.tab != tab);
    state.news_size = state.news.iter().map(|(size, _)| size).sum();
    state.bodies.forget(tab);
    state.posts.forget(tab);
}

/// All that has happened in some of the tabs since the last call, in order. Whoever watches the
/// others takes theirs.
pub fn take(is_wanted: impl Fn(WebViewId) -> bool) -> Vec<News> {
    if !is_on() {
        return Vec::new();
    }
    let mut state = state();
    state.has_woken = false;
    let (taken, left): (Vec<_>, Vec<_>) =
        std::mem::take(&mut state.news).into_iter().partition(|(_, news)| is_wanted(news.tab));
    state.news = left.into();
    state.news_size = state.news.iter().map(|(size, _)| size).sum();
    taken.into_iter().map(|(_, news)| news).collect()
}

/// The request that a document came with, if its tab was watched then.
pub fn loader_of(page: PipelineId) -> Option<Arc<str>> {
    is_on().then(|| state().loader(Some(page)).map(|loader| loader.name.clone()))?
}

/// Whether a watched tab asks the network for everything. Ends when the tab is not watched any more.
pub fn turn_cache(tab: WebViewId, is_on: bool) {
    let mut state = state();
    if is_on {
        state.without_cache.remove(&tab);
    } else if state.tabs.contains(&tab) {
        state.without_cache.insert(tab);
    }
}

/// The body of an answer, or why it is not there.
pub fn body(tab: WebViewId, request: &str) -> Result<Vec<u8>, &'static str> {
    state().bodies.get(tab, request)
}

/// What the page has sent with a request.
pub fn post_data(tab: WebViewId, request: &str) -> Result<Vec<u8>, &'static str> {
    state().posts.get(tab, request)
}

/// The frame of the whole tab, as [`Asked::frame`] has it.
pub fn frame_of(tab: WebViewId) -> String {
    format!("{:?}", BrowsingContextId::from(tab))
}

/// The name and the kind of a request that is under way, as the news have them.
pub fn about(request: &Request) -> Option<(Arc<str>, Kind)> {
    let mut state = state();
    state.reveal(request.id);
    let record = state.records.get(&request.id)?;
    Some((record.name.clone(), record.kind))
}

/// The headers as texts.
pub fn headers_of(headers: &HeaderMap) -> Headers {
    list(headers)
}

// What is kept.

enum Kept {
    Bytes(Vec<u8>),
    TooLarge,
    Dropped,
}

/// Bodies of requests or of answers, with limits for one and for all.
#[derive(Default)]
struct Bodies {
    largest: usize,
    most: usize,
    size: usize,
    all: HashMap<(WebViewId, Arc<str>), Kept>,
    /// The oldest first.
    order: VecDeque<(WebViewId, Arc<str>)>,
}

impl Bodies {
    fn new(largest: usize, most: usize) -> Self {
        Self { largest, most, ..Self::default() }
    }

    /// Begins anew, as after a redirect.
    fn start(&mut self, tab: WebViewId, request: &Arc<str>) {
        let key = (tab, request.clone());
        match self.all.insert(key.clone(), Kept::Bytes(Vec::new())) {
            Some(Kept::Bytes(before)) => self.size -= before.len(),
            Some(_) => {},
            None => self.order.push_back(key),
        }
        while self.order.len() > MOST_RECORDS {
            self.forget_oldest();
        }
    }

    fn add(&mut self, tab: WebViewId, request: &Arc<str>, bytes: &[u8]) {
        let key = (tab, request.clone());
        let Some(kept) = self.all.get_mut(&key) else {
            return;
        };
        let Kept::Bytes(before) = kept else {
            return;
        };
        if before.len() + bytes.len() > self.largest {
            self.size -= before.len();
            *kept = Kept::TooLarge;
            return;
        }
        before.extend_from_slice(bytes);
        self.size += bytes.len();
        if self.size > self.most {
            // The oldest that has something. This one is never larger than all may be.
            for old in &self.order {
                if self.size <= self.most {
                    break;
                }
                if *old != key
                    && let Some(kept) = self.all.get_mut(old)
                    && let Kept::Bytes(bytes) = kept
                    && !bytes.is_empty()
                {
                    self.size -= bytes.len();
                    *kept = Kept::Dropped;
                }
            }
        }
    }

    fn finish(&mut self, tab: WebViewId, request: &Arc<str>) {
        if let Some(Kept::Bytes(bytes)) = self.all.get_mut(&(tab, request.clone())) {
            bytes.shrink_to_fit();
        }
    }

    fn forget_oldest(&mut self) {
        if let Some(key) = self.order.pop_front()
            && let Some(Kept::Bytes(bytes)) = self.all.remove(&key)
        {
            self.size -= bytes.len();
        }
    }

    fn get(&self, tab: WebViewId, request: &str) -> Result<Vec<u8>, &'static str> {
        match self.all.get(&(tab, request.into())) {
            Some(Kept::Bytes(bytes)) => Ok(bytes.clone()),
            Some(Kept::TooLarge) => Err("The content is too large to be kept"),
            Some(Kept::Dropped) => Err("The content was dropped to make room for newer requests"),
            None => Err("No data found for resource with given identifier"),
        }
    }

    fn forget(&mut self, tab: WebViewId) {
        self.all.retain(|(of, _), kept| {
            if let Kept::Bytes(bytes) = kept
                && *of == tab
            {
                self.size -= bytes.len();
            }
            *of != tab
        });
        self.order.retain(|(of, _)| *of != tab);
    }
}

/// Counts the bytes of a body before they are unpacked. It goes along with the request and the
/// answer as one of their extensions.
#[derive(Clone, Debug, Default)]
pub(crate) struct Meter(Arc<AtomicU64>);

impl Meter {
    pub(crate) fn add(&self, length: usize) {
        self.0.fetch_add(length as u64, Ordering::Relaxed);
    }

    pub(crate) fn set(&self, length: u64) {
        self.0.store(length, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// The count itself, which goes on.
    pub(crate) fn count(&self) -> Arc<AtomicU64> {
        self.0.clone()
    }
}

// What the loader says.

impl State {
    fn tell(&mut self, tab: WebViewId, request: Arc<str>, what: What) {
        let size = size_of_news(&what);
        self.news.push_back((size, News { tab, request, time: now(), what }));
        self.news_size += size;
        while self.news_size > MOST_NEWS
            && let Some((size, _)) = self.news.pop_front()
        {
            self.news_size -= size;
        }
        // Those who have been woken take all.
        if !std::mem::replace(&mut self.has_woken, true)
            && let Some(wake) = &self.wake {
            wake();
        }
    }

    /// The name and the address of the document that a request is for.
    fn loader(&self, page: Option<PipelineId>) -> Option<&Loader> {
        let page = page?;
        self.loaders.iter().rev().find(|loader| loader.page == page)
    }

    fn note_loader(&mut self, page: PipelineId, name: Arc<str>, url: String) {
        self.loaders.retain(|loader| loader.page != page);
        self.loaders.push_back(Loader { page, name, url });
        if self.loaders.len() > MOST_PAGES {
            self.loaders.pop_front();
        }
    }

    /// Whether this is the second of two requests for the same file, one of which was made ahead.
    fn is_second(&mut self, request: &Request, is_early: bool) -> bool {
        let Some(page) = request.pipeline_id else {
            return false;
        };
        if matches!(request.destination, Destination::None | Destination::Document) {
            return false;
        }
        let url = request.current_url();
        self.pairs.retain(|pair| pair.since.elapsed() < PAIR_LIMIT);
        let other = self
            .pairs
            .iter()
            .position(|pair| pair.page == page && pair.url == url && pair.is_early != is_early);
        if let Some(other) = other {
            self.pairs.remove(other);
            return true;
        }
        self.pairs.push_back(Pair { page, url, is_early, since: Instant::now() });
        if self.pairs.len() > MOST_PAIRS {
            self.pairs.pop_front();
        }
        false
    }

    /// Tells about a request that was thought to be the second for something that is there.
    fn reveal(&mut self, id: RequestId) {
        if let Some(record) = self.records.get_mut(&id)
            && let Some(asked) = record.is_secret.take()
        {
            let (tab, name) = (record.tab, record.name.clone());
            self.tell(tab, name, What::Asked(asked));
        }
    }
}

fn size_of_news(what: &What) -> usize {
    let of_headers = |headers: &Headers| {
        let sizes = headers.iter().map(|(name, value)| name.len() + value.len() + 48);
        sizes.sum::<usize>()
    };
    let of_answer = |answer: &Answered| {
        answer.url.len() + answer.status_text.len() + of_headers(&answer.headers)
    };
    256 + match what {
        What::Asked(asked) => {
            asked.url.len()
                + asked.document_url.len()
                + of_headers(&asked.headers)
                + asked.redirect.as_ref().map_or(0, |answer| of_answer(answer))
        },
        What::Sent(headers) => of_headers(headers),
        What::Answered(answer) => of_answer(answer),
        What::Failed(failed) => failed.reason.len(),
        What::Said(words) => words.bytes.len(),
        What::Finished(_) | What::Closed => 0,
    }
}

fn cut(text: &str, longest: usize) -> String {
    if text.len() <= longest {
        return text.to_owned();
    }
    format!("{}…", &text[..text.floor_char_boundary(longest)])
}

fn address(url: &ServoUrl) -> String {
    let longest = if url.scheme() == "data" { LONGEST_DATA_URL } else { LONGEST_URL };
    cut(url.as_str(), longest)
}

fn list(headers: &HeaderMap) -> Headers {
    let mut room = LONGEST_HEADERS;
    let mut all = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let value = match value.to_str() {
            Ok(text) => text.to_owned(),
            // As scripts see it: each byte is a letter.
            Err(_) => value.as_bytes().iter().map(|byte| char::from(*byte)).collect(),
        };
        let value = cut(&value, room);
        room = room.saturating_sub(name.as_str().len() + value.len());
        all.push((name.as_str().to_owned(), value));
        if room == 0 {
            break;
        }
    }
    all
}

fn kind_of(request: &Request, is_early: bool) -> Kind {
    if matches!(request.mode, RequestMode::WebSocket { .. }) {
        return WEB_SOCKET;
    }
    match request.destination {
        Destination::Document if is_early => "Prefetch",
        _ if request.initiator == Initiator::Prefetch => "Prefetch",
        Destination::Document | Destination::Frame | Destination::IFrame => DOCUMENT,
        Destination::Style | Destination::Xslt => "Stylesheet",
        Destination::Image => "Image",
        Destination::Audio | Destination::Video => "Media",
        Destination::Track => "TextTrack",
        Destination::Font => "Font",
        Destination::Script
        | Destination::Worker
        | Destination::SharedWorker
        | Destination::ServiceWorker
        | Destination::AudioWorklet
        | Destination::PaintWorklet => "Script",
        Destination::Manifest => "Manifest",
        Destination::Report => "Ping",
        Destination::None => {
            let accepts = request.headers.get(header::ACCEPT);
            if accepts.is_some_and(|kind| kind.as_bytes() == b"text/event-stream") {
                "EventSource"
            } else {
                // The engine does not say whether it was `XMLHttpRequest`.
                "Fetch"
            }
        },
        _ => "Other",
    }
}

/// The address with the scheme that the page has used.
fn url_of(request: &Request) -> ServoUrl {
    match request.mode {
        RequestMode::WebSocket { .. } => request.original_url(),
        _ => request.current_url(),
    }
}

/// A request goes to its next address. Call this before anything is asked for there.
pub(crate) fn asked(request: &mut Request) {
    if !is_on() {
        return;
    }
    let Some(tab) = request.target_webview_id else {
        return;
    };
    let mut state = state();
    if !state.tabs.contains(&tab)
        || request.is_internal_request == InternalRequest::Yes
        || request.current_url().scheme() == "about"
    {
        return;
    }
    if state.without_cache.contains(&tab) && request.cache_mode != CacheMode::OnlyIfCached {
        request.cache_mode = CacheMode::Reload;
    }
    note(&mut state, tab, request);
}

fn note(state: &mut State, tab: WebViewId, request: &Request) {
    let time = now();
    let is_page = request.mode == RequestMode::Navigate;
    let mut before = state.records.remove(&request.id);
    if before.is_none() && is_page && request.redirect_count > 0 {
        // Another process goes on with it, with another number.
        let to = request.current_url();
        let same = state.records.iter().find(|(_, record)| {
            record.tab == tab && record.redirect.as_ref().is_some_and(|(url, _)| *url == to)
        });
        let same = same.map(|(id, _)| *id);
        before = same.and_then(|id| state.records.remove(&id));
    }
    if is_page {
        // Those that nobody has followed.
        state.records.retain(|_, record| {
            record.redirect.is_none() || time - record.times.asked < PAIR_LIMIT.as_secs_f64()
        });
    }
    if state.records.len() >= MOST_RECORDS {
        return;
    }
    let is_early = is_early_request(request.id);
    let kind = kind_of(request, is_early);
    let (redirect, name, secret) = match before {
        Some(Record { redirect: Some((_, answer)), name, is_secret, .. }) => {
            (Some(answer), Some(name), is_secret)
        },
        _ => (None, None, None),
    };
    let is_secret = match redirect {
        Some(_) => secret.is_some(),
        None => state.is_second(request, is_early),
    };
    let name = name.unwrap_or_else(|| request.id.0.to_string().into());
    let url = address(&url_of(request));
    let is_document = kind == DOCUMENT && is_page;
    if is_document && let Some(page) = request.pipeline_id {
        state.note_loader(page, name.clone(), url.clone());
    }
    let (loader, document_url) = match state.loader(request.pipeline_id) {
        Some(loader) => (loader.name.clone(), loader.url.clone()),
        // The page was there before anybody watched, or this is not for a page.
        None => {
            let url = match &request.referrer {
                Referrer::Client(url) | Referrer::ReferrerUrl(url) => address(url),
                Referrer::NoReferrer => String::new(),
            };
            ("".into(), url)
        },
    };
    let is_whole_tab = is_document && request.destination == Destination::Document;
    let asked = Box::new(Asked {
        url: url.clone(),
        method: cut(request.method.as_str(), 100),
        headers: list(&request.headers),
        has_body: request.body.is_some(),
        kind,
        page: request.pipeline_id,
        frame: is_whole_tab.then(|| frame_of(tab)),
        loader,
        document_url,
        initiator: match request.destination {
            Destination::None => "script",
            _ if request.parser_metadata == ParserMetadata::ParserInserted || is_early => "parser",
            _ => "other",
        },
        wall_time: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |time| time.as_secs_f64()),
        redirect,
    });
    let mut record = Record {
        tab,
        name: name.clone(),
        kind,
        url,
        times: Times { asked: time, ..Times::default() },
        protocol: None,
        meter: Meter::default(),
        head: 0,
        decoded: 0,
        redirect: None,
        is_secret: None,
        is_early_page: is_early && request.destination == Destination::Document,
        before_answer: (kind == WEB_SOCKET).then(Vec::new),
    };
    if is_secret {
        record.is_secret = Some(asked);
        state.records.insert(request.id, record);
    } else {
        state.records.insert(request.id, record);
        state.tell(tab, name, What::Asked(asked));
    }
}

/// The headers are complete and go to the server.
pub(crate) fn sent(request: &Request) {
    if !is_on() {
        return;
    }
    let mut state = state();
    state.reveal(request.id);
    let Some(record) = state.records.get_mut(&request.id) else {
        return;
    };
    record.times.sent = Some(now());
    // It can go there twice, as when a site wants a password.
    record.meter = Meter::default();
    let (tab, name) = (record.tab, record.name.clone());
    let headers = list(&request.headers);
    if record.is_early_page {
        let page = EarlyPage { url: record.url.clone(), sent: headers.clone() };
        state.early_pages.insert(tab, page);
    }
    state.tell(tab, name, What::Sent(headers));
}

/// What counts the bytes of the answer, if somebody wants to know.
pub(crate) fn meter(id: RequestId) -> Option<Meter> {
    if !is_on() {
        return None;
    }
    state().records.get(&id).map(|record| record.meter.clone())
}

/// Takes note of what a request sends.
#[derive(Clone)]
pub(crate) struct Post(WebViewId, Arc<str>);

pub(crate) fn post(request: &Request) -> Option<Post> {
    if !is_on() || request.body.is_none() {
        return None;
    }
    let mut state = state();
    let record = state.records.get(&request.id)?;
    let post = Post(record.tab, record.name.clone());
    state.posts.start(post.0, &post.1);
    Some(post)
}

impl Post {
    pub(crate) fn add(&self, bytes: &[u8]) {
        state().posts.add(self.0, &self.1, bytes);
    }
}

/// The headers of an answer have come from the network.
pub(crate) fn received(request: &Request, version: Version, headers: &HeaderMap) {
    if !is_on() {
        return;
    }
    let mut state = state();
    if let Some(record) = state.records.get_mut(&request.id) {
        record.times.answered = Some(now());
        record.protocol = Some(match version {
            Version::HTTP_09 => "http/0.9",
            Version::HTTP_10 => "http/1.0",
            Version::HTTP_2 => "h2",
            Version::HTTP_3 => "h3",
            _ => "http/1.1",
        });
        // The first line, and what is between names and values.
        let length = |(name, value): (&header::HeaderName, &header::HeaderValue)| {
            name.as_str().len() + value.len() + 4
        };
        record.head = 19 + headers.iter().map(length).sum::<usize>() as u64;
    }
}

fn describe(record: &Record, response: &Response, is_download: bool) -> Answered {
    let response = response.actual_response();
    let content_type = response.headers.get(header::CONTENT_TYPE);
    let content_type = content_type.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
    let mut parts = content_type.split(';').map(str::trim);
    let mime_type = cut(&parts.next().unwrap_or_default().to_ascii_lowercase(), 200);
    let charset = parts.find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.trim().eq_ignore_ascii_case("charset").then(|| value.trim_matches(['"', ' ']))
    });
    Answered {
        url: record.url.clone(),
        kind: record.kind,
        status: response.status.raw_code(),
        status_text: cut(&String::from_utf8_lossy(response.status.message()), 1000),
        headers: list(&response.headers),
        mime_type,
        charset: cut(charset.unwrap_or_default(), 100),
        source: match response.cache_state {
            CacheState::None => Source::Network,
            CacheState::Validated => Source::Validated,
            CacheState::Local | CacheState::Partial => Source::Cache,
        },
        protocol: record.protocol,
        is_encrypted: response.tls_security_info.is_some(),
        times: record.times,
        is_download,
    }
}

/// The page gets this answer, after all that can still stop it. `is_download` is only asked for if
/// somebody wants to know.
pub(crate) fn answered(request: &Request, response: &Response, is_download: impl FnOnce() -> bool) {
    if !is_on() || response.is_network_error() {
        return;
    }
    if let Some(to) = redirect_of_page(request, response) {
        // Not only when the request has ended: the page's thread may have asked for the next address
        // by then, and that would look like a request of its own.
        return redirected(request, response, to);
    }
    // Not while the state is locked.
    let is_download = is_download();
    let mut state = state();
    let Some(record) = state.records.get(&request.id) else {
        return;
    };
    if record.is_secret.is_some() {
        return;
    }
    let (tab, name) = (record.tab, record.name.clone());
    let mut answer = Box::new(describe(record, response, is_download));
    if record.kind == DOCUMENT
        && answer.source == Source::Cache
        && let Some(page) = state.early_pages.remove(&tab)
        && page.url == answer.url
    {
        answer.source = Source::Early;
        state.tell(tab, name.clone(), What::Sent(page.sent));
    }
    state.tell(tab, name.clone(), What::Answered(answer));
    // The WebSocket is open already, and can even be closed again.
    let record = state.records.get_mut(&request.id);
    for what in record.and_then(|record| record.before_answer.take()).unwrap_or_default() {
        if matches!(what, What::Closed) {
            state.records.remove(&request.id);
        }
        state.tell(tab, name.clone(), what);
    }
}

/// The answer sends the request to another address, where [`asked`] tells about it.
pub(crate) fn redirected(request: &Request, response: &Response, to: &ServoUrl) {
    if !is_on() {
        return;
    }
    let mut state = state();
    if let Some(record) = state.records.get_mut(&request.id)
        && record.redirect.is_none()
    {
        let answer = Box::new(describe(record, response, false));
        record.redirect = Some((to.clone(), answer));
    }
}

/// The embedder's filter sends the request elsewhere, before anything has been asked for.
pub(crate) fn sent_elsewhere(request: &mut Request) {
    if !is_on() {
        return;
    }
    {
        let mut state = state();
        let Some(record) = state.records.get_mut(&request.id) else {
            return;
        };
        let to = request.current_url();
        let answer = Answered {
            url: record.url.clone(),
            kind: record.kind,
            status: 307,
            status_text: "Internal Redirect".into(),
            headers: vec![("location".into(), address(&to))],
            mime_type: String::new(),
            charset: String::new(),
            source: Source::Network,
            protocol: None,
            is_encrypted: false,
            times: record.times,
            is_download: false,
        };
        record.redirect = Some((to, Box::new(answer)));
    }
    asked(request);
}

/// Another page takes over the answer.
pub(crate) fn moved(from: RequestId, request: &Request) {
    if !is_on() || from == request.id {
        return;
    }
    let mut state = state();
    if let Some(record) = state.records.remove(&from) {
        if let Some(page) = request.pipeline_id {
            let (name, url) = (record.name.clone(), record.url.clone());
            state.note_loader(page, name, url);
        }
        state.records.insert(request.id, record);
    }
}

/// Keeps the body of an answer.
pub(crate) struct Body(RequestId, WebViewId, Arc<str>);

pub(crate) fn keep_body(request: &Request) -> Option<Body> {
    if !is_on() {
        return None;
    }
    let mut state = state();
    let record = state.records.get(&request.id)?;
    if record.is_secret.is_some() || record.redirect.is_some() {
        return None;
    }
    let body = Body(request.id, record.tab, record.name.clone());
    state.bodies.start(body.1, &body.2);
    Some(body)
}

impl Body {
    pub(crate) fn add(&self, bytes: &[u8]) {
        let mut state = state();
        // Nobody may be watching any more.
        if let Some(record) = state.records.get_mut(&self.0) {
            record.decoded += bytes.len() as u64;
            state.bodies.add(self.1, &self.2, bytes);
        }
    }
}

/// The request is over, or goes on elsewhere.
pub(crate) fn ended(request: &Request, response: &Response) {
    if !is_on() {
        return;
    }
    let error = response.get_network_error();
    let is_cancelled = response.aborted.load(Ordering::Acquire);
    if error.is_none()
        && !is_cancelled
        && let Some(to) = redirect_of_page(request, response)
    {
        return redirected(request, response, to);
    }
    let mut state = state();
    let is_talk = state
        .records
        .get(&request.id)
        .is_some_and(|record| record.kind == WEB_SOCKET);
    if is_talk && error.is_none() && !is_cancelled {
        // It has just begun. `Talk` tells about the end.
        return;
    }
    if error.is_some() {
        // What was refused before it was sent was not in the cache either.
        state.reveal(request.id);
    }
    let Some(record) = state.records.remove(&request.id) else {
        return;
    };
    if record.is_secret.is_some() {
        return;
    }
    let (tab, name) = (record.tab, record.name.clone());
    state.bodies.finish(tab, &name);
    let what = match error {
        None if !is_cancelled => {
            let came = record.meter.get();
            What::Finished(Sizes {
                transferred: record.head + came,
                // What goes to a file is not looked at.
                decoded: if record.decoded == 0 { came } else { record.decoded },
            })
        },
        error => What::Failed(failure(record.kind, error.unwrap_or(&NetworkError::LoadCancelled))),
    };
    state.tell(tab, name, what);
}

fn failure(kind: Kind, error: &NetworkError) -> Failed {
    let blocked = match error {
        NetworkError::ResourceLoadError(reason) if reason == BLOCKED => Some("inspector"),
        NetworkError::ContentSecurityPolicy => Some("csp"),
        NetworkError::MixedContent => Some("mixed-content"),
        NetworkError::Nosniff | NetworkError::MimeType(_) => Some("content-type"),
        NetworkError::SubresourceIntegrity => Some("subresource-integrity"),
        NetworkError::CrossOriginResponse => Some("origin"),
        NetworkError::InvalidPort => Some("other"),
        _ => None,
    };
    // Without the secret for the certificate that some of them have.
    let reason = match error {
        NetworkError::LoadCancelled => "net::ERR_ABORTED".to_owned(),
        error => cut(&format!("{error:?}"), 2000),
    };
    Failed {
        kind,
        reason,
        blocked,
        is_cancelled: matches!(error, NetworkError::LoadCancelled),
    }
}

/// Tells that a request was cancelled if [`ended`] does not come, because nobody waits for the fetch
/// any more.
pub(crate) struct Following(Option<RequestId>);

pub(crate) fn follow(request: &Request) -> Following {
    Following(is_on().then_some(request.id))
}

impl Following {
    /// [`ended`] has been called.
    pub(crate) fn finish(mut self) {
        self.0 = None;
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        let Some(id) = self.0 else { return };
        let mut state = state();
        if let Some(record) = state.records.remove(&id)
            && record.is_secret.is_none()
        {
            let what = What::Failed(failure(record.kind, &NetworkError::LoadCancelled));
            state.tell(record.tab, record.name, what);
        }
    }
}

/// An open WebSocket. Dropping it tells that it is closed.
pub(crate) struct Talk(RequestId);

impl Talk {
    pub(crate) fn new(request: &Request) -> Self {
        Self(request.id)
    }

    pub(crate) fn sent(&self, message: &Message) {
        self.said(message, true);
    }

    pub(crate) fn heard(&self, message: &Message) {
        self.said(message, false);
    }

    fn said(&self, message: &Message, is_from_page: bool) {
        if !is_on() {
            return;
        }
        let (bytes, is_text) = match message {
            Message::Text(text) => (text.as_bytes(), true),
            Message::Binary(bytes) => (&bytes[..], false),
            _ => return,
        };
        let mut state = state();
        // It may have begun before anybody watched.
        let Some(record) = state.records.get_mut(&self.0) else {
            return;
        };
        let (tab, name) = (record.tab, record.name.clone());
        let words = What::Said(Words {
            is_from_page,
            is_text,
            bytes: bytes[..bytes.len().min(LONGEST_WORDS)].to_vec(),
            length: bytes.len(),
        });
        match &mut record.before_answer {
            Some(before) => before.push(words),
            None => state.tell(tab, name, words),
        }
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        if is_on() {
            let mut state = state();
            if let Some(record) = state.records.get_mut(&self.0)
                && let Some(before) = &mut record.before_answer
            {
                before.push(What::Closed);
            } else if let Some(record) = state.records.remove(&self.0) {
                state.tell(record.tab, record.name, What::Closed);
            }
        }
    }
}

/// Whether nothing may come from the cache for this tab. Then fetching ahead is of no use either.
pub(crate) fn is_cache_off(tab: Option<WebViewId>) -> bool {
    is_on() && tab.is_some_and(|tab| state().without_cache.contains(&tab))
}
