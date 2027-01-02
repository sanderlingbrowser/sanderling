/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: lets the embedder block and change requests where they are made, on the network's own
//! threads. Asking the embedder's main thread would hold up every request.

use std::collections::BTreeSet;
use std::future::Future;
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use http::header::HeaderMap;
use http::{Method, StatusCode};
use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use net_traits::NetworkError;
use net_traits::http_status::HttpStatus;
use ipc_channel::ipc;
use ipc_channel::router::ROUTER;
use net_traits::request::{
    BodyChunkRequest, BodyChunkResponse, Destination, Request, create_request_body_with_bytes,
};
use servo_url::ServoUrl;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tower::Service;
pub use tokio::sync::oneshot::Sender;

use crate::hosts::replace_host;

use crate::http_cache::is_early_page;

/// What to do with a request.
#[derive(Default)]
pub struct Verdict {
    pub action: Action,
    /// Changes the headers of the response.
    pub headers: Option<Box<dyn FnOnce(&mut HeaderMap) + Send>>,
}

#[derive(Default)]
pub enum Action {
    #[default]
    Continue,
    /// Fails the request. A frame gets an empty page instead.
    Block,
    /// Answers with something empty that is valid for what is asked for.
    Empty,
    /// Goes on with another address.
    Redirect(ServoUrl),
    /// Answers with the resource at another address. The page does not notice.
    Substitute(ServoUrl),
    /// Answers with this, as if the site had. Only for watchers.
    Answer(Box<Written>),
    /// Fails the request for this reason. Only for watchers.
    Fail(String),
}

/// An answer that no site has given.
pub struct Written {
    pub status: StatusCode,
    pub status_text: Vec<u8>,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// What is different about a request that goes on. The page does not notice.
#[derive(Default)]
pub struct Change {
    pub url: Option<ServoUrl>,
    pub method: Option<Method>,
    pub body: Option<Vec<u8>>,
}

/// A step in the life of a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    /// Before anything is sent, for each address that the request goes to.
    BeforeRequest,
    /// The headers are complete. Not for what comes from the cache.
    BeforeSendHeaders,
    SendHeaders,
    HeadersReceived,
    /// A server or a proxy wants a name and a password.
    AuthRequired,
    BeforeRedirect,
    ResponseStarted,
    Completed,
    ErrorOccurred,
}

/// What is known about a request at some stage.
#[derive(Clone)]
pub struct Moment<'a> {
    pub stage: Stage,
    pub request: &'a Request,
    /// For `BeforeRequest`, if [`RequestFilter::wants_body`]: what the request sends.
    pub body: Option<&'a [u8]>,
    /// Those of the request or of the response, by stage.
    pub headers: Option<&'a HeaderMap>,
    pub status: Option<&'a HttpStatus>,
    pub redirect_url: Option<&'a ServoUrl>,
    pub is_from_cache: bool,
    pub error: Option<&'a NetworkError>,
    /// For `AuthRequired`: the host and the port of who asks.
    pub challenger: Option<(&'a str, u16)>,
    /// For `AuthRequired`: whether that is a proxy.
    pub is_proxy: bool,
}

/// What a watcher wants to happen. `Action::Substitute` is not for watchers.
#[derive(Default)]
pub struct Reply {
    pub action: Action,
    /// Takes the place of the headers.
    pub headers: Option<HeaderMap>,
    /// For `AuthRequired`: a name and a password.
    pub credentials: Option<(String, String)>,
    /// For `BeforeRequest`.
    pub change: Option<Change>,
}

/// The request waits for this. If it is dropped, the request goes on.
pub type Wait = Pin<Box<dyn Future<Output = Reply> + Send>>;

pub fn reply_channel<T>() -> (oneshot::Sender<T>, oneshot::Receiver<T>) {
    oneshot::channel()
}

pub trait RequestFilter: Send + Sync {
    /// Called for each request and for each redirect.
    fn check(&self, request: &Request) -> Verdict;

    /// Takes out the addresses that a connection may not go to, of those that the name of a host
    /// was found to stand for. The connection is made to the very addresses that are left, so a
    /// name cannot mean something else a moment later. Not called when a proxy looks up the names.
    fn check_addresses(&self, _host: &str, _addresses: &mut Vec<SocketAddr>) {}

    /// Whether what came from a host may be kept on the disk, for after the next start.
    fn may_keep(&self, _host: &str) -> bool {
        true
    }

    /// Called before something from the disk stands for the answer of a host, for which nobody
    /// looks up its name then. If this returns false, the host is asked.
    fn check_kept(&self, _host: &str) -> bool {
        true
    }

    /// Whether a host is in the local network, as far as it is known since the start.
    fn is_local(&self, _host: &str) -> Option<bool> {
        Some(false)
    }

    /// The same for a page which is fetched before anybody has opened it. The tab still shows
    /// another page, and may never go to this one.
    fn check_early_page(&self, request: &Request) -> Verdict;

    /// Whether `watch` wants to see what this request sends.
    fn wants_body(&self, _request: &Request) -> bool {
        false
    }

    /// How long a request waits for the answer of `watch`.
    fn wait_limit(&self) -> Duration {
        WAIT_LIMIT
    }

    /// Called for the stages of [`set_watched_stages`]. Only the first five can wait.
    fn watch(&self, _moment: Moment) -> Option<Wait> {
        None
    }
}

/// How long a request waits for an answer.
const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// A bit for each stage. While nobody watches, this is all that a request looks at.
static WATCHED: AtomicU16 = AtomicU16::new(0);

pub fn set_watched_stages(stages: impl IntoIterator<Item = Stage>) {
    let bits = stages
        .into_iter()
        .fold(0, |bits, stage| bits | 1 << stage as u16);
    WATCHED.store(bits, Ordering::Release);
}

fn is_watched(stage: Stage) -> bool {
    WATCHED.load(Ordering::Acquire) & 1 << stage as u16 != 0
}

/// Whether anybody follows requests step by step. They would take a page that is fetched early for
/// one that is opened, and could not change its headers any more when it is.
pub(crate) fn has_watchers() -> bool {
    WATCHED.load(Ordering::Acquire) != 0
}

static FILTER: RwLock<Option<Arc<dyn RequestFilter>>> = RwLock::new(None);

/// The filter is for the whole process.
pub fn set_request_filter(filter: Option<Arc<dyn RequestFilter>>) {
    *FILTER.write().unwrap_or_else(PoisonError::into_inner) = filter;
}

pub(crate) fn check(request: &Request) -> Verdict {
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner).clone();
    filter
        .map(|filter| {
            if is_early_page(request) {
                filter.check_early_page(request)
            } else {
                filter.check(request)
            }
        })
        .unwrap_or_default()
}

/// Whether the answer of this address may be kept on the disk.
pub(crate) fn may_keep(url: &ServoUrl) -> bool {
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner);
    (filter.as_ref()).is_none_or(|filter| url.host_str().is_none_or(|host| filter.may_keep(host)))
}

/// Whether what the disk has for this address may be used.
pub(crate) fn check_kept(url: &ServoUrl) -> bool {
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner);
    (filter.as_ref())
        .is_none_or(|filter| url.host_str().is_none_or(|host| filter.check_kept(host)))
}

/// Whether a host is in the local network, as far as it is known since the start.
pub(crate) fn is_local(host: &str) -> Option<bool> {
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner);
    filter.as_ref().map_or(Some(false), |filter| filter.is_local(host))
}

/// Whether a connection that was made for this host leads into the local network although the host
/// has a name, which can lead elsewhere later.
pub(crate) fn leads_here(stream: &TcpStream, host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    if host.parse::<IpAddr>().is_ok() || *replace_host(host) != *host {
        return false;
    }
    stream.peer_addr().is_ok_and(|address| {
        let address = match address.ip() {
            IpAddr::V4(address) => address.to_string(),
            IpAddr::V6(address) => format!("[{address}]"),
        };
        is_local(&address) == Some(true)
    })
}

/// In the process for the network: names that led into the local network and lead to the internet
/// by now. There is no filter to ask, so the browser says it.
static MOVED: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

pub(crate) fn set_moved(host: String) {
    MOVED.write().unwrap_or_else(PoisonError::into_inner).insert(host);
}

/// Whether the name of a host leads to the internet by now. A page from there must not get a
/// connection into the local network that is still open from before.
pub(crate) fn has_moved(host: &str) -> bool {
    match &*FILTER.read().unwrap_or_else(PoisonError::into_inner) {
        Some(filter) => filter.is_local(host) == Some(false),
        None => MOVED.read().unwrap_or_else(PoisonError::into_inner).contains(host),
    }
}

/// Leaves only the addresses that the filter allows for a host.
pub(crate) fn allowed_addresses(
    host: &str,
    addresses: impl Iterator<Item = SocketAddr>,
) -> std::io::Result<Vec<SocketAddr>> {
    let mut allowed: Vec<_> = addresses.collect();
    if let Some(filter) = &*FILTER.read().unwrap_or_else(PoisonError::into_inner) {
        filter.check_addresses(host, &mut allowed);
    }
    if allowed.is_empty() {
        return Err(std::io::Error::other(
            "this name leads to an address that may not be used",
        ));
    }
    Ok(allowed)
}

/// Looks up names like hyper's own resolver, and asks the filter about what it finds.
#[derive(Clone)]
pub(crate) struct Resolver(GaiResolver);

impl Resolver {
    pub(crate) fn new() -> Self {
        Self(GaiResolver::new())
    }
}

impl Service<Name> for Resolver {
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    type Response = std::vec::IntoIter<SocketAddr>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let host = name.as_str().to_owned();
        let found = self.0.call(name);
        Box::pin(async move { Ok(allowed_addresses(&host, found.await?)?.into_iter()) })
    }
}

/// Tells the watcher. The caller waits for what this returns.
pub(crate) fn tell<'a>(
    stage: Stage,
    request: &'a Request,
    fill_in: impl FnOnce(&mut Moment<'a>),
) -> impl Future<Output = Reply> + Send + 'static {
    let wait = is_watched(stage)
        .then(|| FILTER.read().unwrap_or_else(PoisonError::into_inner).clone())
        .flatten()
        .and_then(|filter| {
            let mut moment = Moment {
                stage,
                request,
                body: None,
                headers: None,
                status: None,
                redirect_url: None,
                is_from_cache: false,
                error: None,
                challenger: None,
                is_proxy: false,
            };
            fill_in(&mut moment);
            let limit = filter.wait_limit();
            filter.watch(moment).map(|wait| (wait, limit))
        });
    async move {
        match wait {
            Some((wait, limit)) => tokio::time::timeout(limit, wait)
                .await
                .unwrap_or_default(),
            None => Reply::default(),
        }
    }
}

/// What the request sends, if the watcher wants to see it. It can still be sent after this.
pub(crate) async fn body_for_watcher(request: &mut Request) -> Option<Vec<u8>> {
    let body = request.body.as_ref().filter(|body| !body.source_is_null())?;
    if !is_watched(Stage::BeforeRequest) {
        return None;
    }
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    if !filter.wants_body(request) {
        return None;
    }
    let (sender, receiver) = oneshot::channel();
    {
        let stream = body.clone_stream();
        let stream = stream.lock().clone()?;
        let (chunks, heard) = ipc::channel().ok()?;
        stream.send(BodyChunkRequest::Connect(chunks)).ok()?;
        stream.send(BodyChunkRequest::Chunk).ok()?;
        let (mut sender, mut bytes) = (Some(sender), Vec::new());
        ROUTER.add_typed_route(
            heard,
            Box::new(move |chunk| match chunk {
                Ok(BodyChunkResponse::Chunk(chunk)) => {
                    bytes.extend_from_slice(&chunk);
                    let _ = stream.send(BodyChunkRequest::Chunk);
                },
                Ok(BodyChunkResponse::Done) => {
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(mem::take(&mut bytes));
                    }
                },
                _ => drop(sender.take()),
            }),
        );
    }
    let bytes = receiver.await.ok()?;
    // What has been read is gone.
    request.body = Some(create_request_body_with_bytes(bytes.clone()));
    Some(bytes)
}

/// [`tell`] for stages where nothing can be changed.
pub(crate) fn notify<'a>(
    stage: Stage,
    request: &'a Request,
    fill_in: impl FnOnce(&mut Moment<'a>),
) {
    drop(tell(stage, request, fill_in));
}

pub(crate) fn blocked() -> NetworkError {
    NetworkError::ResourceLoadError(BLOCKED.into())
}

pub const BLOCKED: &str = "blocked by an ad blocker or an extension";

/// The type and the content for [`Action::Empty`].
pub(crate) fn empty(destination: Destination) -> (&'static str, &'static [u8]) {
    match destination {
        Destination::Image => (
            "image/gif",
            // One transparent pixel.
            b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\0\0\0!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;",
        ),
        Destination::None => ("application/json", b"{}"),
        Destination::Style => ("text/css", b""),
        _ => ("text/javascript", b""),
    }
}
