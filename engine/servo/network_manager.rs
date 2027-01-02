/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use http::{HeaderMap, HeaderValue, Method, header};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{
    CacheMode, CredentialsMode, RedirectMode, Referrer, RequestBuilder, RequestId, RequestMode,
    ServiceWorkersMode, create_request_body_with_content,
};
use net_traits::{
    CoreResourceMsg, FetchChannels, FetchResponseMsg, MessageData, Metadata, ResourceThreads,
    WebSocketDomAction, WebSocketNetworkEvent, cancel_and_forget_async_fetch, fetch_async,
};
use parking_lot::Mutex;
use profile_traits::generic_callback::GenericCallback as ProfileGenericCallback;
use servo_base::generic_channel::{self, LazyCallback, lazy_callback};
use servo_base::id::WebViewId;
use servo_constellation_traits::EmbedderToConstellationMessage;
use servo_url::ServoUrl;
use url::Url;

use crate::proxies::ConstellationProxy;

#[derive(Clone, Debug, PartialEq)]
pub struct CacheEntry {
    key: String,
}

impl CacheEntry {
    pub fn new(key: String) -> Self {
        Self { key }
    }

    pub fn key(&self) -> &str {
        &self.key
    }
}

/// Provides APIs for managing network-related state.
///
/// `NetworkManager` is responsible for data owned by the networking layer,
/// such as the HTTP cache. This data is not considered site data and is
/// therefore intentionally separate from `SiteDataManager`.
pub struct NetworkManager {
    public_resource_threads: ResourceThreads,
    private_resource_threads: ResourceThreads,
    constellation_proxy: ConstellationProxy,
}

/// Sanderling: fetches files for the browser itself, without cookies. Can be sent to other threads.
#[derive(Clone)]
pub struct Downloader(ResourceThreads);

impl Downloader {
    /// Waits for the whole file. None if it cannot be had, or is longer than `limit` bytes.
    pub fn get(&self, url: Url, limit: usize) -> Option<Vec<u8>> {
        self.fetch(Self::request(url), limit, &|_| true)
    }

    /// The same, but gives up once nothing has come for a while, or it takes far too long.
    pub fn get_or_give_up(&self, url: Url, limit: usize) -> Option<Vec<u8>> {
        self.fetch_within(Self::request(url), limit, Some(Self::PATIENCE), &|_| true)
    }

    const PATIENCE: Patience = Patience {
        between: Duration::from_secs(30),
        whole: Duration::from_secs(300),
    };

    /// The same, and says each time something has come how many bytes there are. It ends once
    /// `progress` returns false.
    pub fn get_with_progress(
        &self,
        url: Url,
        limit: usize,
        progress: &dyn Fn(usize) -> bool,
    ) -> Option<Vec<u8>> {
        self.fetch(Self::request(url), limit, progress)
    }

    /// Waits for a file that a page has loaded before, asked for as the page did, except that no
    /// cookies go along. What the cache has of it is not asked for again.
    pub fn get_again(&self, url: Url, page: &Url, limit: usize) -> Option<Vec<u8>> {
        let page = ServoUrl::parse(&page.origin().ascii_serialization()).ok()?;
        let mut request = Self::request(url)
            .cache_mode(CacheMode::ForceCache)
            .origin(page.origin());
        request.referrer = Referrer::ReferrerUrl(page);
        request.headers.remove(header::USER_AGENT);
        // So the rules for pages hold for it, such as those for the local network.
        request.is_browsers_own = false;
        self.fetch_within(request, limit, Some(Self::PATIENCE), &|_| true)
    }

    /// Posts this JSON, and waits until the server has it. Returns whether it has taken it.
    pub fn send(&self, url: Url, json: String) -> bool {
        let mut request = Self::request(url)
            .method(Method::POST)
            .redirect_mode(RedirectMode::Error)
            .body(Some(create_request_body_with_content(json)));
        let json = HeaderValue::from_static("application/json");
        request.headers.insert(header::CONTENT_TYPE, json);
        self.fetch(request, 1024, &|_| true).is_some()
    }

    /// Opens a WebSocket for the browser itself. `then` hears what happens, on another thread. A name
    /// and a password in the address become a login.
    pub fn listen_to(
        &self,
        url: Url,
        mut then: impl FnMut(ConnectionEvent) + Send + 'static,
    ) -> Option<Connection> {
        let (actions, receiver) = lazy_callback();
        let actions = Arc::new(Mutex::new(actions));
        // Without it, the network code gives up before it has sent the last words.
        let mut until_closed = Some(actions.clone());
        let events = ProfileGenericCallback::new(move |event: Result<WebSocketNetworkEvent, _>| {
            let event = match event {
                Ok(WebSocketNetworkEvent::ConnectionEstablished { .. }) => ConnectionEvent::Open,
                Ok(WebSocketNetworkEvent::MessageReceived(MessageData::Text(text))) => {
                    ConnectionEvent::Text(text)
                },
                Ok(WebSocketNetworkEvent::MessageReceived(MessageData::Binary(_))) |
                Ok(WebSocketNetworkEvent::ReportCSPViolations(_)) => return,
                Ok(WebSocketNetworkEvent::Close(..) | WebSocketNetworkEvent::Fail) | Err(_) => {
                    until_closed = None;
                    ConnectionEvent::Closed
                },
            };
            then(event);
        });
        let channels = FetchChannels::WebSocket {
            event_sender: events.ok()?,
            action_receiver: receiver,
        };
        self.open_socket(url, vec![], channels)?;
        Some(Connection(actions))
    }

    fn open_socket(
        &self,
        url: Url,
        protocols: Vec<String>,
        channels: FetchChannels,
    ) -> Option<()> {
        let request = Self::request(url.clone())
            .mode(RequestMode::WebSocket {
                protocols,
                original_url: ServoUrl::from_url(url),
            })
            .service_workers_mode(ServiceWorkersMode::None)
            .redirect_mode(RedirectMode::Error);
        self.0.core_thread.send(CoreResourceMsg::Fetch(request, channels)).ok()
    }

    fn request(url: Url) -> RequestBuilder {
        let url = ServoUrl::from_url(url);
        let origin = url.origin();
        let mut request = RequestBuilder::new(
            None,
            UrlWithBlobClaim::from_url_without_having_claimed_blob(url),
            Referrer::NoReferrer,
        )
        .origin(origin)
        .credentials_mode(CredentialsMode::Omit)
        // The caller keeps it, and it can be larger than the cache.
        .cache_mode(CacheMode::NoStore)
        // The same from everybody, whatever version, system and language they have.
        .headers(HeaderMap::from_iter([
            (header::USER_AGENT, HeaderValue::from_static("Sanderling")),
            (header::ACCEPT_LANGUAGE, HeaderValue::from_static("en")),
        ]));
        request.is_browsers_own = true;
        request
    }

    fn fetch(
        &self,
        request: RequestBuilder,
        limit: usize,
        progress: &dyn Fn(usize) -> bool,
    ) -> Option<Vec<u8>> {
        self.fetch_within(request, limit, None, progress)
    }

    fn fetch_within(
        &self,
        request: RequestBuilder,
        limit: usize,
        patience: Option<Patience>,
        progress: &dyn Fn(usize) -> bool,
    ) -> Option<Vec<u8>> {
        let id = request.id;
        let (sender, receiver) = std::sync::mpsc::channel();
        fetch_async(
            &self.0.core_thread,
            request,
            None,
            Box::new(move |message| {
                let _ = sender.send(message);
            }),
        );
        let start = Instant::now();
        let next = || match patience {
            Some(patience) => {
                let left = patience.whole.checked_sub(start.elapsed())?;
                receiver.recv_timeout(left.min(patience.between)).ok()
            },
            None => receiver.recv().ok(),
        };
        let mut body = Vec::new();
        while let Some(message) = next() {
            match message {
                FetchResponseMsg::ProcessResponse(_, response) => {
                    let metadata = response.ok()?.metadata().clone();
                    if !metadata.status.is_success() {
                        break;
                    }
                },
                FetchResponseMsg::ProcessResponseChunk(_, chunk) => {
                    body.extend_from_slice(&chunk);
                    if body.len() > limit || !progress(body.len()) {
                        break;
                    }
                },
                FetchResponseMsg::ProcessResponseEOF(_, result, _) => {
                    return result.ok().map(|()| body);
                },
                _ => {},
            }
        }
        // Nobody waits for the rest.
        cancel_and_forget_async_fetch(vec![id], &self.0.core_thread);
        None
    }
}

/// How long to wait for a file.
#[derive(Clone, Copy)]
struct Patience {
    /// For each next piece of it.
    between: Duration,
    whole: Duration,
}

/// Sanderling: a WebSocket of the browser itself. Dropping it closes the connection.
pub struct Socket {
    actions: LazyCallback<WebSocketDomAction>,
    events: Receiver<WebSocketNetworkEvent>,
}

/// The connection is gone.
#[derive(Debug)]
pub struct SocketClosed;

impl Downloader {
    /// Waits until the server has answered. It goes the way that connections of pages go, but
    /// without cookies, and the server has to speak this protocol.
    pub fn connect(&self, url: Url, protocol: &str, longest_wait: Duration) -> Option<Socket> {
        let (actions, action_receiver) = lazy_callback();
        let (sender, events) = channel();
        let event_sender = ProfileGenericCallback::new(move |event| {
            if let Ok(event) = event {
                let _ = sender.send(event);
            }
        })
        .ok()?;
        let channels = FetchChannels::WebSocket {
            event_sender,
            action_receiver,
        };
        self.open_socket(url, vec![protocol.to_owned()], channels)?;
        let socket = Socket { actions, events };
        let until = Instant::now() + longest_wait;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            match socket.events.recv_timeout(wait).ok()? {
                WebSocketNetworkEvent::ConnectionEstablished { protocol_in_use } => {
                    return (protocol_in_use.as_deref() == Some(protocol)).then_some(socket);
                },
                WebSocketNetworkEvent::Fail | WebSocketNetworkEvent::Close(..) => return None,
                _ => {},
            }
        }
    }
}

impl Socket {
    pub fn send(&self, message: Vec<u8>) -> Result<(), SocketClosed> {
        let message = WebSocketDomAction::SendMessage(MessageData::Binary(message));
        self.actions.send(message).map_err(|_| SocketClosed)
    }

    /// None if nothing has come in this time.
    pub fn receive(&self, longest_wait: Duration) -> Result<Option<Vec<u8>>, SocketClosed> {
        let until = Instant::now() + longest_wait;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(wait) {
                Ok(WebSocketNetworkEvent::MessageReceived(MessageData::Binary(message))) => {
                    return Ok(Some(message));
                },
                Ok(WebSocketNetworkEvent::Fail | WebSocketNetworkEvent::Close(..)) |
                Err(RecvTimeoutError::Disconnected) => return Err(SocketClosed),
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Ok(_) => {},
            }
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.actions.send(WebSocketDomAction::Close(Some(1000), None));
    }
}

/// Sanderling: an open WebSocket of the browser, see [`Downloader::listen_to`]. Closes when it is
/// dropped.
pub struct Connection(Arc<Mutex<LazyCallback<WebSocketDomAction>>>);

#[derive(Debug, PartialEq)]
pub enum ConnectionEvent {
    Open,
    Text(String),
    /// Also if it could not be opened. Nothing of use comes after this.
    Closed,
}

impl Connection {
    pub fn send(&self, text: String) {
        let _ = self.0.lock().send(WebSocketDomAction::SendMessage(MessageData::Text(text)));
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.0.lock().send(WebSocketDomAction::Close(None, None));
    }
}

/// Sanderling: what a server says about a file before it sends it.
#[derive(Clone, Debug)]
pub struct FileHead {
    /// After redirects.
    pub url: Url,
    pub mime_type: Option<String>,
    /// The character set that the server names.
    pub charset: Option<String>,
    /// The `Content-Disposition` header, which can have a name.
    pub disposition: Option<Vec<u8>>,
    pub length: Option<u64>,
}

/// Sanderling: why there is no file.
#[derive(Clone, Debug, PartialEq)]
pub enum FileProblem {
    /// The server's answer, such as 404.
    Status(u16),
    Network(String),
}

pub enum FilePart {
    Bytes(Vec<u8>),
    /// Everything has arrived, or something went wrong.
    End(Result<(), FileProblem>),
    /// Nothing has come for as long as the caller wanted to wait.
    Nothing,
}

/// Sanderling: a file that the user wants to keep, as it arrives. Dropping it stops that.
pub struct FileStream {
    threads: ResourceThreads,
    id: RequestId,
    messages: Receiver<FetchResponseMsg>,
    /// How many bytes are missing, if the server has said how many there are.
    left: Option<u64>,
}

impl Downloader {
    /// Fetches a file with the user's cookies. If it is of a `page`, it comes the way that the page
    /// has loaded it, from what is kept if possible. Otherwise it is as if the user had opened the
    /// address.
    pub fn stream(&self, url: Url, page: Option<&Url>, webview: Option<WebViewId>) -> FileStream {
        let url = ServoUrl::from_url(url);
        let page = page.cloned().map(ServoUrl::from_url);
        let origin = page.as_ref().unwrap_or(&url).origin();
        let cache_mode = match page {
            Some(_) => CacheMode::ForceCache,
            None => CacheMode::NoStore,
        };
        let request = RequestBuilder::new(
            webview,
            UrlWithBlobClaim::from_url_without_having_claimed_blob(url),
            page.map_or(Referrer::NoReferrer, Referrer::ReferrerUrl),
        )
        .origin(origin)
        .credentials_mode(CredentialsMode::Include)
        .cache_mode(cache_mode);
        let id = request.id;
        let (sender, messages) = channel();
        fetch_async(
            &self.0.core_thread,
            request,
            None,
            Box::new(move |message| {
                let _ = sender.send(message);
            }),
        );
        FileStream {
            threads: self.0.clone(),
            id,
            messages,
            left: None,
        }
    }
}

impl FileStream {
    /// Waits for what the server says about the file. Call this once, first.
    pub fn head(&mut self, longest_wait: Duration) -> Result<FileHead, FileProblem> {
        let until = Instant::now() + longest_wait;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            let message = self.messages.recv_timeout(wait);
            match message.map_err(|_| FileProblem::Network("The server does not answer".into()))? {
                FetchResponseMsg::ProcessResponse(_, Ok(response)) => {
                    let metadata = Metadata::from(response);
                    if !metadata.status.is_success() {
                        return Err(FileProblem::Status(metadata.status.raw_code()));
                    }
                    let headers = metadata.headers.as_ref();
                    let header = |name| headers.and_then(|headers| headers.get(name));
                    let has_encoding = header(header::CONTENT_ENCODING).is_some();
                    self.left = header(header::CONTENT_LENGTH)
                        .filter(|_| !has_encoding)
                        .and_then(|length| length.to_str().ok()?.trim().parse().ok());
                    let content_type = metadata.content_type.map(|kind| kind.into_inner().to_string());
                    return Ok(FileHead {
                        url: metadata.final_url.into_url(),
                        mime_type: content_type
                            .and_then(|kind| Some(kind.split(';').next()?.trim().to_ascii_lowercase())),
                        charset: metadata.charset,
                        disposition: header(header::CONTENT_DISPOSITION)
                            .map(|value| value.as_bytes().to_vec()),
                        length: self.left,
                    });
                },
                FetchResponseMsg::ProcessResponse(_, Err(error)) |
                FetchResponseMsg::ProcessResponseEOF(_, Err(error), _) => {
                    return Err(FileProblem::Network(format!("{error:?}")));
                },
                FetchResponseMsg::ProcessResponseEOF(..) => {
                    return Err(FileProblem::Network("There was no answer".into()));
                },
                _ => {},
            }
        }
    }

    /// The next part of the content.
    pub fn next(&mut self, longest_wait: Duration) -> FilePart {
        let until = Instant::now() + longest_wait;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(wait) {
                Ok(FetchResponseMsg::ProcessResponseChunk(_, chunk)) => {
                    if let Some(left) = &mut self.left {
                        *left = left.saturating_sub(chunk.len() as u64);
                    }
                    return FilePart::Bytes(chunk.to_vec());
                },
                Ok(FetchResponseMsg::ProcessResponseEOF(_, result, _)) => {
                    let result = match result {
                        Err(error) => Err(FileProblem::Network(format!("{error:?}"))),
                        Ok(()) if self.left.is_some_and(|left| left > 0) => {
                            Err(FileProblem::Network("The connection broke off".into()))
                        },
                        Ok(()) => Ok(()),
                    };
                    return FilePart::End(result);
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout) => return FilePart::Nothing,
                Err(RecvTimeoutError::Disconnected) => {
                    let problem = FileProblem::Network("The connection broke off".into());
                    return FilePart::End(Err(problem));
                },
            }
        }
    }
}

impl Drop for FileStream {
    fn drop(&mut self) {
        // Does nothing if everything has arrived.
        cancel_and_forget_async_fetch(vec![self.id], &self.threads.core_thread);
    }
}

impl NetworkManager {
    /// Sanderling: see [`Downloader`].
    pub fn downloader(&self) -> Downloader {
        Downloader(self.public_resource_threads.clone())
    }

    pub(crate) fn new(
        public_resource_threads: ResourceThreads,
        private_resource_threads: ResourceThreads,
        constellation_proxy: ConstellationProxy,
    ) -> Self {
        Self {
            public_resource_threads,
            private_resource_threads,
            constellation_proxy,
        }
    }

    /// Returns cache entries currently stored in the HTTP cache.
    ///
    /// The returned list contains one [`CacheEntry`] per unique cache key
    /// (URL) for which the networking layer currently maintains cached
    /// responses.
    ///
    /// Both public and private browsing contexts are included in the result.
    ///
    /// Note: The networking layer currently only implements an in-memory HTTP
    /// cache. Support for an on-disk cache is under development.
    pub fn cache_entries(&self) -> Vec<CacheEntry> {
        let public_entries = self.public_resource_threads.cache_entries();
        let private_entries = self.private_resource_threads.cache_entries();

        let unique_keys: HashSet<String> = public_entries
            .into_iter()
            .chain(private_entries)
            .map(|entry| entry.key)
            .collect();

        unique_keys.into_iter().map(CacheEntry::new).collect()
    }

    /// Clears the network (HTTP) cache.
    ///
    /// This removes all cached network responses maintained by the networking
    /// layer for both public and private browsing contexts.
    ///
    /// Note: The networking layer currently only implements an in-memory HTTP
    /// cache. Support for an on-disk cache is under development.
    pub fn clear_cache(&self) {
        self.public_resource_threads.clear_cache();
        self.private_resource_threads.clear_cache();
        // Sanderling: compiled scripts are copies of files too.
        servo_constellation::forget_machine_code();
    }

    /// Set the network online state. This controls the value of [`navigator.onLine`]
    /// and may fire `online` and `offline` events in web content.
    ///
    /// [`navigator.onLine`]: https://html.spec.whatwg.org/multipage/#dom-navigator-online
    pub fn set_online_state(&self, online: bool) {
        self.constellation_proxy
            .send(EmbedderToConstellationMessage::SetNetworkOnlineState(
                online,
            ));
    }

    /// Stores the http cache to disk.
    pub fn store_http_cache_to_disk(&self) {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.constellation_proxy
            .send(EmbedderToConstellationMessage::StoreCacheToDisk(sender));
        let _ = receiver.recv();
    }
}
