/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what servers send is read in a process of its own, which is locked in: the encryption,
//! HTTP, WebSockets, and what is compressed. All decisions stay in the browser's process: which
//! requests there are, their cookies, filters, redirects, the cache.
//!
//! That process ([`serve`]) cannot connect to anything. It asks for each connection and gets an open
//! socket, and only to a site for which the browser has a request. It also asks whether a certificate
//! is good, as that takes files or services of the system. So the browser looks up names, connects and
//! checks certificates, and reads nothing else that comes from a server.
//!
//! [`Desk`] is the browser's side, and [`Door`] the way to the browser in the other process. If that
//! process ends, its requests fail, and the next one starts another process.

use std::collections::{HashMap, HashSet};
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc as blocking};
use std::task::{Context, Poll, ready};
use std::thread;
use std::time::{Duration, Instant};

use async_tungstenite::WebSocketStream;
use async_tungstenite::tokio::{ClientStream, client_async_tls_with_connector_and_config};
use bytes::Bytes;
use futures::{Future, FutureExt, Stream, StreamExt};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, Uri, Version};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, SizeHint};
use hyper::ext::ReasonPhrase;
use log::warn;
use net_traits::{NetworkError, ServoCipherSuite, ServoNamedGroup, ServoProtocolVersion};
use parking_lot::Mutex;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_rustls::TlsConnector;
use tower::Service;
use tungstenite::protocol::CloseFrame;
use tungstenite::{ClientRequestBuilder, Message};

use crate::async_runtime::{init_async_runtime, spawn_blocking, spawn_task, spawn_task_with_handle};
use crate::connector::{
    BoxedBody, CertificateVerificationOverrideVerifier, Clients, ConnectionError,
    ServoHttpConnector, TlsConfig, TlsHandshakeInfo, crypto_provider, send,
};
use crate::decoder::{BodyStreamError, Decoder};
use crate::inspector::Meter;
use crate::proxy::{self, Failure, ProxyStream, Reason, Route, Routes, Server};
use crate::request_filter::{has_moved, leads_here, set_moved};

/// How much of one answer or one request can be on its way between the processes.
const WINDOW: usize = 4 << 20;
/// How much is taken note of at once.
const STEP: usize = 256 * 1024;
const PART: usize = 64 * 1024;
/// How long a connection may still be asked for after its request has ended: another one may already
/// wait for it.
const GRACE: Duration = Duration::from_secs(15);
/// How often the process can end by itself in a minute. Then there is a pause.
const MOST_CRASHES: usize = 10;

/// What starts the process. With its number, and something that waits for its end when it is dropped.
pub type Start = fn(Content) -> Option<(Box<dyn Send>, u32)>;

/// All that the process gets.
#[derive(Deserialize, Serialize)]
pub struct Content {
    orders: GenericReceiver<Order>,
    news: GenericSender<News>,
}

/// With whether the value is a secret, which HTTP/2 then does not put into its tables.
type Headers = Vec<(String, Bytes, bool)>;

/// For the process.
#[derive(Deserialize, Serialize)]
enum Order {
    Request {
        id: u64,
        is_private: bool,
        routes: Vec<Route>,
        method: String,
        address: String,
        headers: Headers,
        body: Length,
        is_secure: bool,
        /// Whether to say how long the answer was before it was unpacked.
        is_measured: bool,
    },
    /// A WebSocket.
    Talk {
        id: u64,
        is_private: bool,
        routes: Vec<Route>,
        address: String,
        host: String,
        port: u16,
        headers: Headers,
    },
    /// A part of the body of a request.
    Part(u64, Bytes),
    /// The body is complete.
    End(u64),
    Say(u64, Words),
    /// The browser has used so much of an answer.
    Used(u64, usize),
    Cancel(u64),
    /// Connects to a site that is likely to get a request.
    Prepare { routes: Vec<Route>, address: String, unless_connected: bool },
    /// The name of this host leads to the internet now, and no longer into the local network.
    Moved(String),
    /// The answer to [`News::Dial`].
    Dialed(u64, Result<Dialed, Refused>),
    /// The answer to [`News::Verify`].
    Verified(u64, Result<(), String>),
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Length {
    Nothing,
    Known(u64),
    Unknown,
}

#[derive(Deserialize, Serialize)]
enum Words {
    Text(String),
    Bytes(Bytes),
    Close(Option<(u16, String)>),
}

#[derive(Deserialize, Serialize)]
struct Dialed {
    socket: Socket,
    /// Whether it leads into the local network, though the name of its host could move.
    is_local: bool,
    /// The proxy at the other end, with the name and the password for it.
    proxy: Option<(Server, Option<(String, String)>)>,
}

#[derive(Debug, Deserialize, Serialize)]
enum Refused {
    Proxy(Failure),
    Other(String),
}

/// For the browser.
#[derive(Deserialize, Serialize)]
enum News {
    /// Asks for a connection.
    Dial {
        id: u64,
        site: Site,
        /// Proxies that have turned out not to work.
        without: Vec<Server>,
    },
    Verify {
        id: u64,
        is_private: bool,
        /// The one of the server first.
        certificates: Vec<Bytes>,
        name: String,
        revocation: Bytes,
    },
    ProxyFailed(Failure),
    Answer(u64, Answer),
}

#[derive(Deserialize, Serialize)]
enum Answer {
    Head(Box<Head>),
    /// Before all others: the first part of the body has come with the head. If that is all, with
    /// how it has ended.
    Start(Box<Head>, Bytes, Option<Option<BodyTrouble>>),
    /// There is no answer.
    Failed(Trouble),
    Part(Bytes),
    Words(Words),
    /// With the last part.
    End(Bytes, Option<BodyTrouble>),
    /// The process has passed on so much of the request's body.
    Used(usize),
    /// Before the end, if it was asked for: the length of the body before it was unpacked.
    Size(u64),
}

#[derive(Deserialize, Serialize)]
struct Head {
    status: u16,
    reason: Option<Bytes>,
    version: u8,
    headers: Headers,
    encryption: Option<Encryption>,
    proxy: Option<Server>,
    /// Whether the body was compressed. It is not any more.
    was_encoded: bool,
}

#[derive(Deserialize, Serialize)]
struct Encryption {
    protocol_version: Option<ServoProtocolVersion>,
    cipher_suite: Option<ServoCipherSuite>,
    group: Option<ServoNamedGroup>,
    alpn_protocol: Option<String>,
    certificates: Vec<Bytes>,
    used_ech: bool,
}

/// An error, as two texts: one with all that has led to it.
#[derive(Debug, Deserialize, Serialize)]
struct Trouble {
    details: String,
    text: String,
    proxy: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
struct BodyTrouble {
    is_from_decoder: bool,
    text: String,
}

/// Where a connection leads to, and which ways there are.
#[derive(Clone, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct Site {
    is_private: bool,
    routes: Vec<Route>,
    /// Without brackets.
    host: String,
    port: u16,
}

impl Site {
    fn new(is_private: bool, routes: &Routes, address: &Uri) -> Self {
        let is_encrypted = matches!(address.scheme_str(), Some("https" | "wss"));
        Self {
            is_private,
            routes: routes.to_vec(),
            host: address.host().unwrap_or_default().trim_matches(['[', ']']).to_owned(),
            port: address.port_u16().unwrap_or(if is_encrypted { 443 } else { 80 }),
        }
    }
}

fn pack(headers: &HeaderMap) -> Headers {
    let pack = |(name, value): (&HeaderName, &HeaderValue)| {
        let bytes = Bytes::copy_from_slice(value.as_bytes());
        (name.as_str().to_owned(), bytes, value.is_sensitive())
    };
    headers.iter().map(pack).collect()
}

fn unpack(headers: Headers) -> HeaderMap {
    let mut map = HeaderMap::with_capacity(headers.len());
    for (name, value, is_secret) in headers {
        if let (Ok(name), Ok(mut value)) =
            (HeaderName::try_from(name), HeaderValue::from_maybe_shared(value))
        {
            value.set_sensitive(is_secret);
            // Fails only if there are far too many.
            let _ = map.try_append(name, value);
        }
    }
    map
}

const VERSIONS: [Version; 5] =
    [Version::HTTP_09, Version::HTTP_10, Version::HTTP_11, Version::HTTP_2, Version::HTTP_3];

// The browser's side.

/// The browser's side of the process that reads what servers send.
pub struct Desk {
    start: Start,
    state: Mutex<State>,
    verifiers: OnceLock<[CertificateVerificationOverrideVerifier; 2]>,
    connector: ServoHttpConnector,
    next: AtomicU64,
}

#[derive(Default)]
struct State {
    process: Option<Arc<Process>>,
    /// What waits for answers, with the site that it may have connections to.
    open: HashMap<u64, (mpsc::UnboundedSender<Answer>, Site)>,
    /// Sites with requests, how many, and when the last one came or ended.
    sites: HashMap<Site, (usize, Instant)>,
    /// Hosts that the process may have connections to in the local network.
    local_names: HashSet<String>,
    crashes: Vec<Instant>,
}

struct Process {
    orders: GenericSender<Order>,
    number: OnceLock<u32>,
}

impl State {
    fn use_site(&mut self, site: &Site) -> &mut usize {
        self.sites
            .retain(|_, (count, since)| *count > 0 || since.elapsed() < GRACE);
        let entry = self.sites.entry(site.clone()).or_insert((0, Instant::now()));
        entry.1 = Instant::now();
        &mut entry.0
    }
}

impl Desk {
    pub fn new(start: Start) -> Arc<Self> {
        let desk = Arc::new(Self {
            start,
            state: Mutex::default(),
            verifiers: OnceLock::new(),
            connector: ServoHttpConnector::new(),
            next: AtomicU64::new(1),
        });
        // The first page should not have to wait for it.
        desk.process(&mut desk.state.lock());
        desk
    }

    /// The verifiers for normal and for private pages. Nothing is verified before.
    pub(crate) fn use_verifiers(&self, verifiers: [CertificateVerificationOverrideVerifier; 2]) {
        let _ = self.verifiers.set(verifiers);
    }

    /// The process, which is started if there is none.
    fn process(self: &Arc<Self>, state: &mut State) -> Option<Arc<Process>> {
        if let Some(process) = &state.process {
            return Some(process.clone());
        }
        state
            .crashes
            .retain(|time| time.elapsed() < Duration::from_secs(60));
        if state.crashes.len() >= MOST_CRASHES {
            return None;
        }
        let (orders, order_receiver) = generic_channel::channel()?;
        let (news_sender, news) = generic_channel::channel()?;
        let process = Arc::new(Process { orders, number: OnceLock::new() });
        state.process = Some(process.clone());
        let (desk, this) = (Arc::downgrade(self), process.clone());
        let start = self.start;
        let follow = move || {
            // What is sent to it until it runs waits in the channel.
            let started = start(Content { orders: order_receiver, news: news_sender });
            if let Some((_, number)) = &started {
                let _ = this.number.set(*number);
                while let Ok(news) = news.recv() {
                    let Some(desk) = desk.upgrade() else { return };
                    desk.handle(news, &this);
                }
            }
            if let Some(desk) = desk.upgrade() {
                desk.forget(&this);
            }
            drop(started);
        };
        if let Err(error) = thread::Builder::new().name("Network".into()).spawn(follow) {
            warn!("Could not start a thread for the network: {error}");
            state.process = None;
            return None;
        }
        Some(process)
    }

    /// The process has ended by itself.
    fn forget(&self, process: &Arc<Process>) {
        let mut state = self.state.lock();
        if state.process.as_ref().is_some_and(|now| Arc::ptr_eq(now, process)) {
            warn!("The process for the network has ended");
            state.process = None;
            state.crashes.push(Instant::now());
            state.sites.clear();
            // Whoever waits for an answer notices that nobody will send one.
            state.open.clear();
        }
    }

    fn open(
        self: &Arc<Self>,
        site: Site,
        order: impl FnOnce(u64) -> Order,
    ) -> Option<(Ticket, mpsc::UnboundedReceiver<Answer>)> {
        let (sender, answers) = mpsc::unbounded_channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let process = {
            let mut state = self.state.lock();
            let process = self.process(&mut state)?;
            // The request could be from a page that came from the internet under this name, and must
            // not get a connection that is still open from before.
            if state.local_names.contains(&site.host) && has_moved(&site.host) {
                let _ = process.orders.send(Order::Moved(site.host.clone()));
                state.local_names.remove(&site.host);
            }
            *state.use_site(&site) += 1;
            state.open.insert(id, (sender, site));
            process
        };
        let ticket = Ticket { id, desk: self.clone(), process, is_over: AtomicBool::new(false) };
        ticket.send(order(id)).then_some((ticket, answers))
    }

    fn handle(self: &Arc<Self>, news: News, process: &Arc<Process>) {
        match news {
            News::Answer(id, answer) => {
                if let Some((sender, _)) = self.state.lock().open.get(&id) {
                    let _ = sender.send(answer);
                }
            },
            News::Dial { id, site, without } => {
                // It could be taken over, and must not reach anything that no page has asked for.
                let is_wanted = self
                    .state
                    .lock()
                    .sites
                    .get(&site)
                    .is_some_and(|(count, since)| *count > 0 || since.elapsed() < GRACE);
                let (desk, process) = (self.clone(), process.clone());
                spawn_task(async move {
                    let result = match is_wanted {
                        true => desk.dial(site, without, &process).await,
                        false => Err(Refused::Other("nobody has asked for this site".into())),
                    };
                    let _ = process.orders.send(Order::Dialed(id, result));
                });
            },
            News::Verify { id, is_private, certificates, name, revocation } => {
                let (desk, process) = (self.clone(), process.clone());
                spawn_blocking(move || {
                    let result = desk.verify(is_private, certificates, name, &revocation);
                    let _ = process.orders.send(Order::Verified(id, result));
                });
            },
            News::ProxyFailed(failure) => proxy::remember_failure(&failure),
        }
    }

    async fn dial(
        &self,
        site: Site,
        without: Vec<Server>,
        process: &Process,
    ) -> Result<Dialed, Refused> {
        let mut problem = Refused::Other("there is no way to this site".into());
        for route in proxy::in_order(&site.routes.into()) {
            let (stream, is_local, proxy) = match route {
                Route::Direct => {
                    let host = match site.host.contains(':') {
                        true => format!("[{}]", site.host),
                        false => site.host.clone(),
                    };
                    let address = format!("http://{host}:{}", site.port)
                        .parse()
                        .map_err(|error| Refused::Other(format!("{error}")))?;
                    let stream = self.connector.clone().call(address).await;
                    let stream = stream.map_err(|error| Refused::Other(format!("{error:?}")))?;
                    let stream = stream.into_inner();
                    let is_local = leads_here(&stream, &site.host);
                    if is_local {
                        let mut state = self.state.lock();
                        if has_moved(&site.host) {
                            let error = "the name of this site leads elsewhere by now";
                            return Err(Refused::Other(error.into()));
                        }
                        state.local_names.insert(site.host.clone());
                    }
                    (stream, is_local, None)
                },
                Route::Through(server) if without.contains(&server) => continue,
                Route::Through(server) => match proxy::reach(&server).await {
                    Ok(stream) => {
                        let credentials = proxy::credentials(&server);
                        (stream, false, Some((server, credentials)))
                    },
                    Err(failure) => {
                        proxy::remember_failure(&failure);
                        problem = Refused::Proxy(failure);
                        continue;
                    },
                },
            };
            let socket = Socket::pack(stream, *process.number.wait());
            let socket = socket.map_err(|error| Refused::Other(format!("{error:?}")))?;
            return Ok(Dialed { socket, is_local, proxy });
        }
        Err(problem)
    }

    fn verify(
        &self,
        is_private: bool,
        certificates: Vec<Bytes>,
        name: String,
        revocation: &[u8],
    ) -> Result<(), String> {
        let verifiers = self.verifiers.get().ok_or("there is nobody to ask")?;
        let certificates: Vec<_> = certificates
            .iter()
            .map(|certificate| CertificateDer::from(&certificate[..]))
            .collect();
        let (first, others) = certificates.split_first().ok_or("there is no certificate")?;
        let name = ServerName::try_from(name).map_err(|error| error.to_string())?;
        verifiers[usize::from(is_private)]
            .verify_server_cert(first, others, &name, revocation, UnixTime::now())
            .map(|_| ())
            .map_err(|error| format!("{error:?}"))
    }
}

/// Something that waits for answers. Without it, they are of no use to anybody.
struct Ticket {
    id: u64,
    desk: Arc<Desk>,
    process: Arc<Process>,
    /// Whether the process has nothing more to do for it.
    is_over: AtomicBool,
}

impl Ticket {
    fn send(&self, order: Order) -> bool {
        self.process.orders.send(order).is_ok()
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.desk.state.lock();
        if let Some((_, site)) = state.open.remove(&self.id) {
            let count = state.use_site(&site);
            *count = count.saturating_sub(1);
            drop(state);
            if !self.is_over.load(Ordering::Relaxed) {
                self.send(Order::Cancel(self.id));
            }
        }
    }
}

/// Sends requests for normal or for private pages.
#[derive(Clone)]
pub struct Client {
    pub(crate) desk: Arc<Desk>,
    pub(crate) is_private: bool,
}

const ENDED: &str = "The part of the browser that talks to servers has stopped.";

impl Client {
    /// `certificate` returns the one of this site if it was refused.
    pub(crate) async fn request(
        &self,
        routes: &Routes,
        request: Request<BoxedBody>,
        is_secure: bool,
        certificate: impl FnOnce() -> Option<CertificateDer<'static>>,
    ) -> Result<Response<Decoder>, NetworkError> {
        let (mut head, body) = request.into_parts();
        let meter = head.extensions.remove::<Meter>();
        let hint = body.size_hint();
        let length = match hint.exact() {
            Some(0) => Length::Nothing,
            Some(length) => Length::Known(length),
            None => Length::Unknown,
        };
        let ended = || NetworkError::HttpError(ENDED.into());
        let site = Site::new(self.is_private, routes, &head.uri);
        let order = |id| Order::Request {
            id,
            is_private: self.is_private,
            routes: routes.to_vec(),
            method: head.method.as_str().to_owned(),
            address: head.uri.to_string(),
            headers: pack(&head.headers),
            body: length,
            is_secure,
            is_measured: meter.is_some(),
        };
        let (ticket, mut answers) = self.desk.open(site, order).ok_or_else(ended)?;
        let ticket = Arc::new(ticket);
        let window = (!matches!(length, Length::Nothing)).then(|| Arc::new(Semaphore::new(WINDOW)));
        // Ends with the answer or with this future, whatever comes first.
        let _feeding = window.clone().map(|window| {
            let (id, process) = (ticket.id, ticket.process.clone());
            AbortOnDrop(spawn_task_with_handle(feed(id, process, body, window)))
        });
        loop {
            let answer = answers.recv().await.ok_or_else(ended)?;
            let (answer, first) = match answer {
                Answer::Start(head, bytes, end) => (Answer::Head(head), Some((bytes, end))),
                answer => (answer, None),
            };
            match answer {
                Answer::Used(length) => {
                    if let Some(window) = &window {
                        window.add_permits(length.min(WINDOW));
                    }
                },
                Answer::Size(size) => {
                    if let Some(meter) = &meter {
                        meter.set(size);
                    }
                },
                Answer::Head(head) => {
                    let was_encoded = head.was_encoded;
                    let first = first.map(|(bytes, end)| match end {
                        Some(trouble) => Answer::End(bytes, trouble),
                        None => Answer::Part(bytes),
                    });
                    let feeding = _feeding;
                    let mut answer =
                        Arriving { answers, ticket, feeding, window, used: 0, first, end: None, meter: meter.clone(), was_encoded };
                    if matches!(answer.first, Some(Answer::End(..))) {
                        answer.finish();
                    }
                    let decoder = Decoder::from_apart(answer, was_encoded);
                    let mut response = head.unpack(decoder);
                    if let (Ok(response), Some(meter)) = (&mut response, meter) {
                        response.extensions_mut().insert(meter);
                    }
                    return response.map_err(|error| NetworkError::HttpError(error.to_string()));
                },
                Answer::Failed(trouble) => {
                    ticket.is_over.store(true, Ordering::Relaxed);
                    warn!("network error: {}", trouble.details);
                    if let Some(failure) = &trouble.proxy {
                        return Err(crate::http_loader::describe_proxy_failure(failure));
                    }
                    return Err(NetworkError::from_error_texts(
                        &trouble.details,
                        trouble.text,
                        certificate(),
                    ));
                },
                _ => return Err(ended()),
            }
        }
    }

    pub(crate) fn prepare(&self, routes: &Routes, address: &Uri, unless_connected: bool) {
        let process = {
            let mut state = self.desk.state.lock();
            state.use_site(&Site::new(false, routes, address));
            self.desk.process(&mut state)
        };
        if let Some(process) = process {
            let _ = process.orders.send(Order::Prepare {
                routes: routes.to_vec(),
                address: address.to_string(),
                unless_connected,
            });
        }
    }

    /// Opens a WebSocket. `host` and `port` say where it is.
    pub(crate) async fn talk(
        &self,
        routes: &Routes,
        address: String,
        (host, port): (String, u16),
        headers: &HeaderMap,
    ) -> Result<(Response<Option<Vec<u8>>>, Talk), String> {
        let host = host.trim_matches(['[', ']']).to_owned();
        let site = Site {
            is_private: self.is_private,
            routes: routes.to_vec(),
            host: host.clone(),
            port,
        };
        let order = |id| Order::Talk {
            id,
            is_private: self.is_private,
            routes: routes.to_vec(),
            address,
            host,
            port,
            headers: pack(headers),
        };
        let (ticket, mut answers) = self.desk.open(site, order).ok_or(ENDED)?;
        match answers.recv().await.ok_or(ENDED)? {
            Answer::Head(head) => {
                let response = head.unpack(None).map_err(|error| error.to_string())?;
                Ok((response, Talk { answers, ticket }))
            },
            Answer::Failed(trouble) => Err(trouble.details),
            _ => Err(ENDED.into()),
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Sends the body of a request, as fast as the process passes it on.
async fn feed(id: u64, process: Arc<Process>, mut body: BoxedBody, window: Arc<Semaphore>) {
    while let Some(Ok(frame)) = body.frame().await {
        let Ok(mut bytes) = frame.into_data() else {
            continue;
        };
        while !bytes.is_empty() {
            let part = bytes.split_to(bytes.len().min(PART));
            let Ok(permit) = window.acquire_many(part.len() as u32).await else {
                return;
            };
            permit.forget();
            if process.orders.send(Order::Part(id, part)).is_err() {
                return;
            }
        }
    }
    let _ = process.orders.send(Order::End(id));
}

impl Head {
    fn unpack<T>(self, body: T) -> Result<Response<T>, http::Error> {
        let version = VERSIONS.get(usize::from(self.version));
        let mut response = Response::builder()
            .status(self.status)
            .version(version.copied().unwrap_or(Version::HTTP_11))
            .body(body)?;
        *response.headers_mut() = unpack(self.headers);
        let extensions = response.extensions_mut();
        if let Some(reason) = self.reason
            && let Ok(reason) = ReasonPhrase::try_from(&reason[..])
        {
            extensions.insert(reason);
        }
        if let Some(server) = self.proxy {
            extensions.insert(server);
        }
        if let Some(encryption) = self.encryption {
            let certificates = encryption.certificates.into_iter();
            extensions.insert(TlsHandshakeInfo {
                protocol_version: encryption.protocol_version.map(|version| version.0),
                cipher_suite: encryption.cipher_suite.map(|suite| suite.0),
                kea_group_name: encryption.group.map(|group| group.0),
                signature_scheme_name: None,
                alpn_protocol: encryption.alpn_protocol,
                certificate_chain_der: certificates.map(Into::into).collect(),
                used_ech: encryption.used_ech,
            });
        }
        Ok(response)
    }
}

/// The body of an answer.
pub struct Arriving {
    answers: mpsc::UnboundedReceiver<Answer>,
    ticket: Arc<Ticket>,
    /// Some servers answer before they have the whole request.
    feeding: Option<AbortOnDrop>,
    window: Option<Arc<Semaphore>>,
    used: usize,
    /// What has come with the head.
    first: Option<Answer>,
    /// The end has come, and the last part of the body was given before it.
    end: Option<Option<BodyTrouble>>,
    meter: Option<Meter>,
    was_encoded: bool,
}

impl Arriving {
    /// The process only says how large a body was before it was decoded. Others are counted here,
    /// which saves a message for each answer.
    fn count_bytes(&self, bytes: &Bytes) {
        if let Some(meter) = &self.meter
            && !self.was_encoded
        {
            meter.add(bytes.len());
        }
    }

    /// The process has forgotten it.
    fn finish(&mut self) {
        self.ticket.is_over.store(true, Ordering::Relaxed);
        self.feeding = None;
    }
}

impl Stream for Arriving {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<Option<Self::Item>> {
        loop {
            let answer = match (self.end.take(), self.first.take()) {
                (Some(trouble), _) => Some(Answer::End(Bytes::new(), trouble)),
                (_, Some(answer)) => Some(answer),
                _ => ready!(self.answers.poll_recv(context)),
            };
            let trouble = match answer {
                Some(Answer::Part(bytes)) => {
                    self.used += bytes.len();
                    if self.used >= STEP {
                        let used = std::mem::take(&mut self.used);
                        self.ticket.send(Order::Used(self.ticket.id, used));
                    }
                    self.count_bytes(&bytes);
                    return Poll::Ready(Some(Ok(bytes)));
                },
                Some(Answer::Used(length)) => {
                    if let Some(window) = &self.window {
                        window.add_permits(length.min(WINDOW));
                    }
                    continue;
                },
                Some(Answer::Size(size)) => {
                    if let Some(meter) = &self.meter {
                        meter.set(size);
                    }
                    continue;
                },
                Some(Answer::End(bytes, trouble)) => {
                    self.finish();
                    if !bytes.is_empty() {
                        self.end = Some(trouble);
                        self.count_bytes(&bytes);
                        return Poll::Ready(Some(Ok(bytes)));
                    }
                    trouble
                },
                _ => Some(BodyTrouble { is_from_decoder: false, text: ENDED.into() }),
            };
            self.feeding = None;
            self.answers.close();
            // Nothing comes after an error either.
            while self.answers.try_recv().is_ok() {}
            return Poll::Ready(trouble.map(|trouble| {
                Err(match trouble.is_from_decoder {
                    true => io::Error::new(io::ErrorKind::InvalidData, trouble.text),
                    false => io::Error::other(BodyStreamError(trouble.text.into())),
                })
            }));
        }
    }
}

/// An open WebSocket.
pub(crate) struct Talk {
    answers: mpsc::UnboundedReceiver<Answer>,
    ticket: Ticket,
}

impl Talk {
    /// Returns false if it is closed.
    pub(crate) fn say(&self, message: Message) -> bool {
        let words = match message {
            Message::Text(text) => Words::Text(text.as_str().to_owned()),
            Message::Binary(bytes) => Words::Bytes(bytes),
            _ => return true,
        };
        self.ticket.send(Order::Say(self.ticket.id, words))
    }

    pub(crate) fn close(&self, frame: Option<(u16, String)>) {
        self.ticket
            .send(Order::Say(self.ticket.id, Words::Close(frame)));
    }

    /// None if the connection has failed.
    pub(crate) async fn hear(&mut self) -> Option<Message> {
        match self.answers.recv().await? {
            Answer::Words(Words::Text(text)) => Some(Message::Text(text.into())),
            Answer::Words(Words::Bytes(bytes)) => Some(Message::Binary(bytes)),
            Answer::Words(Words::Close(frame)) => Some(Message::Close(frame.map(to_frame))),
            _ => None,
        }
    }
}

fn to_frame((code, reason): (u16, String)) -> CloseFrame {
    CloseFrame { code: code.into(), reason: reason.into() }
}

// The other process.

/// The way to the browser.
#[derive(Clone)]
pub(crate) struct Door {
    way: Arc<Way>,
    is_private: bool,
}

struct Way {
    news: GenericSender<News>,
    next: AtomicU64,
    dialing: Mutex<HashMap<u64, oneshot::Sender<Result<Dialed, Refused>>>>,
    verifying: Mutex<HashMap<u64, blocking::Sender<Result<(), String>>>>,
}

impl Way {
    fn answer(&self, id: u64, answer: Answer) -> bool {
        self.news.send(News::Answer(id, answer)).is_ok()
    }
}

impl Door {
    /// Connects to a site. With `takes_requests` it is not encrypted, and a proxy for HTTP gets the
    /// requests themselves.
    pub(crate) async fn connect(
        &self,
        routes: &Routes,
        (host, port): (&str, u16),
        takes_requests: bool,
        tls_config: &TlsConfig,
    ) -> Result<ProxyStream, ConnectionError> {
        let other = |error: String| ConnectionError::HttpError(error.into());
        let site = Site {
            is_private: self.is_private,
            routes: routes.to_vec(),
            host: host.to_owned(),
            port,
        };
        let mut without = Vec::new();
        let mut last = None;
        loop {
            let (sender, answer) = oneshot::channel();
            let id = self.way.next.fetch_add(1, Ordering::Relaxed);
            self.way.dialing.lock().insert(id, sender);
            let news = News::Dial { id, site: site.clone(), without: without.clone() };
            self.way
                .news
                .send(news)
                .map_err(|_| other(ENDED.into()))?;
            let dialed = match answer.await.map_err(|_| other(ENDED.into()))? {
                Ok(dialed) => dialed,
                Err(Refused::Proxy(failure)) => return Err(ConnectionError::ProxyError(failure)),
                Err(Refused::Other(error)) => {
                    return Err(last.map_or_else(|| other(error), ConnectionError::ProxyError));
                },
            };
            let stream = dialed
                .socket
                .unpack()
                .map_err(|error| ConnectionError::HttpError(error.into()))?;
            let Some((server, credentials)) = dialed.proxy else {
                return Ok(ProxyStream::direct(stream, dialed.is_local.then(|| host.to_owned())));
            };
            let result = proxy::pass_through(
                &server,
                stream,
                (host, port),
                takes_requests,
                tls_config,
                credentials,
            );
            match result.await {
                Ok(stream) => return Ok(stream),
                Err(failure) => {
                    let _ = self.way.news.send(News::ProxyFailed(failure.clone()));
                    // The others are for when this one is gone, not for what it does not allow.
                    if failure.reason != Reason::Unreachable || without.contains(&server) {
                        return Err(ConnectionError::ProxyError(failure));
                    }
                    without.push(server);
                    last = Some(failure);
                },
            }
        }
    }

    fn tls_config(&self) -> TlsConfig {
        rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .expect("the provider has them")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Verifier(self.clone())))
            .with_no_client_auth()
    }
}

/// Asks the browser about certificates. Whether the server has the key of one is checked here.
struct Verifier(Door);

impl std::fmt::Debug for Verifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Verifier")
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        revocation: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let way = &self.0.way;
        let (sender, answer) = blocking::channel();
        let id = way.next.fetch_add(1, Ordering::Relaxed);
        way.verifying.lock().insert(id, sender);
        let certificates = std::iter::once(end_entity).chain(intermediates);
        let news = News::Verify {
            id,
            is_private: self.0.is_private,
            certificates: certificates.map(|one| Bytes::copy_from_slice(one)).collect(),
            name: server_name.to_str().into_owned(),
            revocation: Bytes::copy_from_slice(revocation),
        };
        let gone = || rustls::Error::General(ENDED.into());
        way.news.send(news).map_err(|_| gone())?;
        // Checking takes the same time in this place when the browser does it all itself. Others go
        // on with their work meanwhile.
        match tokio::task::block_in_place(|| answer.recv()) {
            Ok(Ok(())) => Ok(ServerCertVerified::assertion()),
            Ok(Err(error)) => Err(rustls::Error::General(error)),
            Err(_) => Err(gone()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = crypto_provider().signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, certificate, signature, &algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = crypto_provider().signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A request or a WebSocket.
struct Running {
    task: tokio::task::AbortHandle,
    window: Arc<Semaphore>,
    feed: Option<mpsc::UnboundedSender<Feed>>,
}

enum Feed {
    Part(Bytes),
    End,
    Words(Words),
}

/// All that the process does. Returns when the browser has ended.
pub fn serve(content: Content) {
    let _runtime = init_async_runtime();
    let way = Arc::new(Way {
        news: content.news,
        next: AtomicU64::new(1),
        dialing: Mutex::default(),
        verifying: Mutex::default(),
    });
    let clients = [false, true].map(|is_private| {
        let door = Door { way: way.clone(), is_private };
        Clients::apart(door.tls_config(), door)
    });
    let running: Arc<Mutex<HashMap<u64, Running>>> = Arc::default();
    let run = |id: u64, feed, window: Arc<Semaphore>, work: Pin<Box<dyn Future<Output = ()> + Send>>| {
        // So that it cannot end before it is in the list.
        let mut all = running.lock();
        let list = running.clone();
        let task = spawn_task_with_handle(async move {
            work.await;
            list.lock().remove(&id);
        });
        let task = task.abort_handle();
        all.insert(id, Running { task, window, feed });
    };
    while let Ok(order) = content.orders.recv() {
        match order {
            Order::Request {
                id,
                is_private,
                routes,
                method,
                address,
                headers,
                body,
                is_secure,
                is_measured,
            } => {
                let (feed, body) = Outgoing::new(id, &way, body);
                let request = Method::from_bytes(method.as_bytes())
                    .map_err(http::Error::from)
                    .and_then(|method| {
                        Request::builder().method(method).uri(address).body(body)
                    });
                let mut request = match request {
                    Ok(request) => request,
                    Err(error) => {
                        way.answer(id, Answer::Failed(trouble(&error)));
                        continue;
                    },
                };
                *request.headers_mut() = unpack(headers);
                let client = clients[usize::from(is_private)].client(&routes.into());
                let window = Arc::new(Semaphore::new(WINDOW));
                let (way, room) = (way.clone(), window.clone());
                run(id, feed, window, Box::pin(async move {
                    match send(&client, request).await {
                        Ok(mut response) => {
                            if is_measured {
                                response.extensions_mut().insert(Meter::default());
                            }
                            pass_on(id, &way, response.map(|body| body.boxed()), is_secure, &room)
                                .await
                        },
                        Err(error) => {
                            way.answer(id, Answer::Failed(trouble(&error)));
                        },
                    }
                }));
            },
            Order::Talk { id, is_private, routes, address, host, port, headers } => {
                let (feed, words) = mpsc::unbounded_channel();
                let door = Door { way: way.clone(), is_private };
                let work = talk(id, door, routes.into(), address, (host, port), headers, words);
                run(id, Some(feed), Arc::new(Semaphore::new(0)), Box::pin(work));
            },
            Order::Part(id, bytes) => pass(&running, id, Feed::Part(bytes)),
            Order::End(id) => pass(&running, id, Feed::End),
            Order::Say(id, words) => pass(&running, id, Feed::Words(words)),
            Order::Used(id, length) => {
                if let Some(running) = running.lock().get(&id) {
                    running.window.add_permits(length.min(WINDOW));
                }
            },
            Order::Cancel(id) => {
                let gone = running.lock().remove(&id);
                if let Some(gone) = gone {
                    gone.task.abort();
                }
            },
            Order::Prepare { routes, address, unless_connected } => {
                if let Ok(address) = address.parse() {
                    clients[0]
                        .connector(&routes.into())
                        .prepare_if(address, unless_connected);
                }
            },
            Order::Moved(host) => set_moved(host),
            Order::Dialed(id, result) => {
                if let Some(waiting) = way.dialing.lock().remove(&id) {
                    let _ = waiting.send(result);
                }
            },
            Order::Verified(id, result) => {
                if let Some(waiting) = way.verifying.lock().remove(&id) {
                    let _ = waiting.send(result);
                }
            },
        }
    }
    // Without waiting for connections to end.
    std::process::exit(0);
}

fn pass(running: &Mutex<HashMap<u64, Running>>, id: u64, feed: Feed) {
    if let Some(Running { feed: Some(sender), .. }) = running.lock().get(&id) {
        let _ = sender.send(feed);
    }
}

fn trouble(error: &(dyn std::error::Error + 'static)) -> Trouble {
    Trouble {
        details: format!("{error:?}"),
        text: error.to_string(),
        proxy: proxy::failure_in(error).cloned(),
    }
}

/// The body of a request, as it comes from the browser.
struct Outgoing {
    id: u64,
    way: Arc<Way>,
    parts: mpsc::UnboundedReceiver<Feed>,
    left: Option<u64>,
}

impl Outgoing {
    fn new(
        id: u64,
        way: &Arc<Way>,
        length: Length,
    ) -> (Option<mpsc::UnboundedSender<Feed>>, BoxedBody) {
        let left = match length {
            Length::Nothing => {
                let nothing = http_body_util::Empty::new().map_err(|error| match error {});
                return (None, nothing.boxed());
            },
            Length::Known(length) => Some(length),
            Length::Unknown => None,
        };
        let (sender, parts) = mpsc::unbounded_channel();
        let body = Self { id, way: way.clone(), parts, left };
        (Some(sender), BoxedBody::new(body))
    }
}

impl Body for Outgoing {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        match ready!(self.parts.poll_recv(context)) {
            Some(Feed::Part(bytes)) => {
                self.way.answer(self.id, Answer::Used(bytes.len()));
                if let Some(left) = &mut self.left {
                    *left = left.saturating_sub(bytes.len() as u64);
                }
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            },
            _ => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.left.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

fn head_of<T>(response: &Response<T>, was_encoded: bool) -> Box<Head> {
    let extensions = response.extensions();
    let encryption = extensions.get::<TlsHandshakeInfo>().map(|info| Encryption {
        protocol_version: info.protocol_version.map(ServoProtocolVersion),
        cipher_suite: info.cipher_suite.map(ServoCipherSuite),
        group: info.kea_group_name.map(ServoNamedGroup),
        alpn_protocol: info.alpn_protocol.clone(),
        certificates: info.certificate_chain_der.iter().cloned().map(Bytes::from).collect(),
        used_ech: info.used_ech,
    });
    let version = VERSIONS.iter().position(|version| *version == response.version());
    Box::new(Head {
        status: response.status().as_u16(),
        reason: extensions
            .get::<ReasonPhrase>()
            .map(|reason| Bytes::copy_from_slice(reason.as_bytes())),
        version: version.unwrap_or(2) as u8,
        headers: pack(response.headers()),
        encryption,
        proxy: extensions.get::<Server>().cloned(),
        was_encoded,
    })
}

/// Sends an answer to the browser, as fast as that uses it.
async fn pass_on(
    id: u64,
    way: &Way,
    response: Response<BoxedBody>,
    is_secure: bool,
    window: &Semaphore,
) {
    let meter = response.extensions().get::<Meter>().cloned();
    let response = Decoder::detect(response, is_secure);
    let was_encoded = response.body().is_encoded();
    let measure = || {
        if let Some(meter) = &meter
            && was_encoded
        {
            way.answer(id, Answer::Size(meter.get()));
        }
    };
    let head = head_of(&response, was_encoded);
    let mut parts = Box::pin(gather(response.into_body()));
    // Each message wakes up the other side, so what is there already goes with the head.
    let mut group = match parts.next().now_or_never() {
        None => {
            if !way.answer(id, Answer::Head(head)) {
                return;
            }
            parts.next().await
        },
        Some(group) => {
            let (bytes, end) = group.unwrap_or_default();
            // Nothing else is on its way yet, so there is room.
            if let Ok(permit) = window.try_acquire_many(bytes.len().min(WINDOW - STEP) as u32) {
                permit.forget();
            }
            let is_over = end.is_some();
            if is_over {
                measure();
            }
            if !way.answer(id, Answer::Start(head, bytes, end)) || is_over {
                return;
            }
            parts.next().await
        },
    };
    while let Some((bytes, end)) = group {
        // A part that is larger than the window waits until nothing else is on its way.
        let size = bytes.len().min(WINDOW - STEP);
        let Ok(permit) = window.acquire_many(size as u32).await else {
            return;
        };
        permit.forget();
        let (answer, is_over) = match end {
            Some(trouble) => {
                measure();
                (Answer::End(bytes, trouble), true)
            },
            None => (Answer::Part(bytes), false),
        };
        if !way.answer(id, answer) || is_over {
            return;
        }
        group = parts.next().await;
    }
}

/// What is there already goes together. The last one says how it has ended.
fn gather(body: Decoder) -> impl Stream<Item = (Bytes, Option<Option<BodyTrouble>>)> {
    futures::stream::unfold(Some(body), |body| async {
        let mut body = body?;
        let mut all: Vec<Bytes> = Vec::new();
        let end = loop {
            let part = match all.is_empty() {
                true => body.next().await,
                false => match body.next().now_or_never() {
                    Some(part) => part,
                    None => break None,
                },
            };
            match part {
                Some(Ok(bytes)) => all.push(bytes),
                None => break Some(None),
                Some(Err(error)) => {
                    break Some(Some(BodyTrouble {
                        is_from_decoder: error.kind() == io::ErrorKind::InvalidData,
                        text: error.to_string(),
                    }));
                },
            }
            if all.iter().map(Bytes::len).sum::<usize>() >= STEP {
                break None;
            }
        };
        let bytes = match all.len() {
            1 => all.remove(0),
            _ => all.concat().into(),
        };
        let left = end.is_none().then_some(body);
        Some(((bytes, end), left))
    })
}

async fn talk(
    id: u64,
    door: Door,
    routes: Routes,
    address: String,
    (host, port): (String, u16),
    headers: Headers,
    mut words: mpsc::UnboundedReceiver<Feed>,
) {
    let mut tls_config = door.tls_config();
    tls_config.alpn_protocols = vec!["http/1.1".into()];
    let open = async {
        let stream = door
            .connect(&routes, (&host, port), false, &tls_config)
            .await
            .map_err(|error| format!("{error:?}"))?;
        let address = address.parse().map_err(|error| format!("{error:?}"))?;
        let mut request = ClientRequestBuilder::new(address);
        for (name, value) in &unpack(headers) {
            let value = value.to_str().map_err(|error| format!("{error:?}"))?;
            request = request.with_header(name.as_str(), value);
        }
        let connector = TlsConnector::from(Arc::new(tls_config));
        client_async_tls_with_connector_and_config(request, stream, Some(connector), None)
            .await
            .map_err(|error| format!("{error:?}"))
    };
    let (mut stream, response): (WebSocketStream<ClientStream<ProxyStream>>, _) = match open.await {
        Ok(opened) => opened,
        Err(details) => {
            let text = details.clone();
            door.way
                .answer(id, Answer::Failed(Trouble { details, text, proxy: None }));
            return;
        },
    };
    door.way.answer(id, Answer::Head(head_of(&response, false)));
    loop {
        let message = tokio::select! {
            said = words.recv() => {
                let result = match said {
                    Some(Feed::Words(Words::Text(text))) => {
                        stream.send(Message::Text(text.into())).await
                    },
                    Some(Feed::Words(Words::Bytes(bytes))) => {
                        stream.send(Message::Binary(bytes)).await
                    },
                    Some(Feed::Words(Words::Close(frame))) => {
                        stream.close(frame.map(to_frame)).await
                    },
                    Some(_) => continue,
                    None => break,
                };
                if let Err(error) = result {
                    warn!("error with a WebSocket: {error:?}");
                }
                continue;
            },
            message = stream.next() => message,
        };
        let words = match message {
            Some(Ok(Message::Text(text))) => Words::Text(text.as_str().to_owned()),
            Some(Ok(Message::Binary(bytes))) => Words::Bytes(bytes),
            Some(Ok(Message::Close(frame))) => Words::Close(
                frame.map(|frame| (frame.code.into(), frame.reason.as_str().to_owned())),
            ),
            Some(Ok(_)) => continue,
            Some(Err(error)) => {
                warn!("error in a WebSocket: {error:?}");
                door.way.answer(id, Answer::End(Bytes::new(), None));
                break;
            },
            None => {
                door.way.answer(id, Answer::End(Bytes::new(), None));
                break;
            },
        };
        let is_last = matches!(words, Words::Close(_));
        if !door.way.answer(id, Answer::Words(words)) || is_last {
            break;
        }
    }
}

/// An open connection on its way to the other process.
#[cfg(unix)]
#[derive(Deserialize, Serialize)]
struct Socket(ipc_channel::ipc::SystemHandle);

#[cfg(unix)]
impl Socket {
    fn pack(stream: TcpStream, _process: u32) -> io::Result<Self> {
        // It stays as it is: it makes nobody wait.
        ipc_channel::ipc::SystemHandle::new_file(stream.into_std()?.into()).map(Self)
    }

    fn unpack(self) -> io::Result<TcpStream> {
        let file = self.0.take_file();
        let file = file.ok_or_else(|| io::Error::other("the connection got lost"))?;
        TcpStream::from_std(file.into())
    }
}

/// The same on Windows, where only the system knows what is in it.
#[cfg(windows)]
#[derive(Deserialize, Serialize)]
struct Socket(Vec<u8>);

#[cfg(windows)]
impl Socket {
    fn pack(stream: TcpStream, process: u32) -> io::Result<Self> {
        sanderling_sandbox::give_socket(stream.into_std()?, process).map(Self)
    }

    fn unpack(self) -> io::Result<TcpStream> {
        TcpStream::from_std(sanderling_sandbox::take_socket(&self.0)?)
    }
}
