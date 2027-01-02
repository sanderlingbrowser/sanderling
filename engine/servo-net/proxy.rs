/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: proxies. Which way a request takes is for the embedder to say, see [`Chooser`], for
//! each request, so that a new choice counts at once. Without one, the preferences count, which come
//! from variables such as `http_proxy`.
//!
//! Each way has its own client, and with it its own connections (see `Clients` in connector.rs). So
//! nothing goes over a connection that was made for another choice, and what is being loaded goes on.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv6Addr};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::HeaderValue;
use hyper_util::client::legacy::connect::{Connected, Connection};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use url::{Host, Url};

use crate::connector::TlsConfig;
use crate::request_filter::has_moved;

/// How long it may take to reach a site through a proxy.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);

/// How long another proxy goes first after one could not be reached. The same as in Chrome.
const REST: Duration = Duration::from_secs(5 * 60);

/// The longest answer that a proxy may give before the connection is there.
const LONGEST_ANSWER: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum Kind {
    Http,
    /// The connection to the proxy itself is encrypted.
    Https,
    Socks4,
    Socks5,
}

/// A proxy.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Server {
    pub kind: Kind,
    /// Without brackets around an IPv6 address.
    pub host: String,
    pub port: u16,
}

impl Server {
    /// From a text such as `socks5://example.com:1080`. `usual` is for one that does not say.
    pub fn parse(text: &str, usual: Kind) -> Option<Self> {
        let text = text.trim();
        let (kind, rest) = match text.split_once("://") {
            Some((scheme, rest)) => (Kind::from_scheme(scheme)?, rest),
            None => (usual, text),
        };
        let rest = rest.split('/').next()?;
        let rest = rest.rsplit('@').next()?;
        let (host, port) = split_port(rest);
        let port = match port {
            Some(port) => port.parse().ok().filter(|port| *port != 0)?,
            None => kind.usual_port(),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let is_valid = !host.is_empty() &&
            host.bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'?' | b'#' | b'@'));
        is_valid.then(|| Self {
            kind,
            host: host.to_ascii_lowercase(),
            port,
        })
    }

    /// The host and the port.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Whether it takes requests for unencrypted sites as they are, and not through a tunnel.
    fn takes_requests(&self) -> bool {
        matches!(self.kind, Kind::Http | Kind::Https)
    }
}

impl fmt::Display for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}://{}", self.kind.scheme(), self.address())
    }
}

impl Kind {
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        Some(match scheme.to_ascii_lowercase().as_str() {
            "http" => Self::Http,
            "https" => Self::Https,
            "socks4" | "socks4a" => Self::Socks4,
            // As in Chrome. The h of curl means that the proxy looks up names, as it always does here.
            "socks" | "socks5" | "socks5h" => Self::Socks5,
            _ => return None,
        })
    }

    pub fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks4 => "socks4",
            Self::Socks5 => "socks5",
        }
    }

    pub fn usual_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
            Self::Socks4 | Self::Socks5 => 1080,
        }
    }
}

/// `host:port`, where the host can be an IPv6 address in brackets or without a port.
fn split_port(text: &str) -> (&str, Option<&str>) {
    match text.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.ends_with(']') => (host, Some(port)),
        _ => (text, None),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum Route {
    Direct,
    Through(Server),
}

/// The first one that works is taken.
pub type Routes = Arc<[Route]>;

static DIRECT: LazyLock<Routes> = LazyLock::new(|| Arc::new([Route::Direct]));

pub fn direct() -> Routes {
    DIRECT.clone()
}

/// What the embedder says about an address.
pub enum Choice {
    Now(Routes),
    /// It has to ask first. An error is a text for the user, and the request fails.
    Later(Pin<Box<dyn Future<Output = Result<Routes, String>> + Send>>),
}

pub trait Chooser: Send + Sync {
    /// Called for each request on the network's threads.
    fn choose(&self, url: &Url) -> Choice;

    /// A request has failed because of a proxy.
    fn failed(&self, _server: &Server) {}
}

static CHOOSER: RwLock<Option<Arc<dyn Chooser>>> = RwLock::new(None);

/// The chooser is for the whole process.
pub fn set_chooser(chooser: Option<Arc<dyn Chooser>>) {
    *CHOOSER.write().unwrap_or_else(PoisonError::into_inner) = chooser;
}

fn chooser() -> Option<Arc<dyn Chooser>> {
    CHOOSER.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// What the preferences say.
static PREFERRED: LazyLock<Rules> = LazyLock::new(|| {
    Rules::from_variables(
        &servo_config::pref!(network_http_proxy_uri),
        &servo_config::pref!(network_https_proxy_uri),
        // Servo has no preference for it.
        "",
        &servo_config::pref!(network_http_no_proxy),
    )
});

pub(crate) fn choose(url: &Url) -> Choice {
    match chooser() {
        Some(chooser) => chooser.choose(url),
        None => Choice::Now(PREFERRED.routes(url)),
    }
}

/// The way that a request to an address takes.
pub(crate) async fn routes(url: &Url) -> Result<Routes, String> {
    let routes = match choose(url) {
        Choice::Now(routes) => routes,
        Choice::Later(answer) => answer.await?,
    };
    if *routes == [Route::Direct] {
        return Ok(routes);
    }
    // The name and the password for the first proxy go with a request for an unencrypted site. No
    // other server may get them, so there is no other one to fall back to.
    let first = routes.iter().find(|route| !is_resting(route));
    if let (Some(first @ Route::Through(server)), "http") = (first, url.scheme()) &&
        server.takes_requests() &&
        CREDENTIALS.lock().contains_key(server)
    {
        return Ok(Arc::new([first.clone()]));
    }
    Ok(routes)
}

/// Goes with a request for an unencrypted site, which the proxy gets as it is.
pub(crate) fn authorization(url: &Url, routes: &Routes) -> Option<HeaderValue> {
    match &**routes {
        [Route::Through(server)] if url.scheme() == "http" && server.takes_requests() => {
            basic(CREDENTIALS.lock().get(server)?)
        },
        _ => None,
    }
}

type Credentials = (String, String);

/// The names and passwords that proxies have asked for, until the browser closes.
static CREDENTIALS: LazyLock<Mutex<HashMap<Server, Credentials>>> = LazyLock::new(Mutex::default);

pub fn set_credentials(server: &Server, credentials: Option<Credentials>) {
    let mut all = CREDENTIALS.lock();
    match credentials {
        Some(credentials) => all.insert(server.clone(), credentials),
        None => all.remove(server),
    };
}

pub(crate) fn credentials(server: &Server) -> Option<Credentials> {
    CREDENTIALS.lock().get(server).cloned()
}

fn basic((name, password): &Credentials) -> Option<HeaderValue> {
    let text = BASE64_STANDARD.encode(format!("{name}:{password}"));
    let mut value = HeaderValue::try_from(format!("Basic {text}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// When a proxy could not be reached.
static FAILED: LazyLock<Mutex<HashMap<Server, Instant>>> = LazyLock::new(Mutex::default);

fn is_resting(route: &Route) -> bool {
    let Route::Through(server) = route else {
        return false;
    };
    (FAILED.lock().get(server)).is_some_and(|since| since.elapsed() < REST)
}

/// The user has changed something, so the proxies may work now.
pub fn forget_failures() {
    FAILED.lock().clear();
}

/// Those that could not be reached lately go last.
pub(crate) fn in_order(routes: &Routes) -> Vec<Route> {
    let (resting, mut ready): (Vec<_>, Vec<_>) = routes.iter().cloned().partition(is_resting);
    ready.extend(resting);
    ready
}

/// Why a proxy did not lead to the site.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Failure {
    pub server: Server,
    pub reason: Reason,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Reason {
    /// The proxy itself cannot be reached.
    Unreachable,
    /// It wants a name and a password, or others than it got. With its words from
    /// `Proxy-Authenticate`, or an empty text.
    NeedsSignIn(String),
    /// It does not lead to this site, and may say why.
    Refused(String),
}

impl fmt::Display for Failure {
    /// People see this text.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let address = self.server.address();
        match &self.reason {
            Reason::Unreachable => write!(
                formatter,
                "The proxy {address} does not answer. It is set in this computer's settings or by an extension."
            ),
            Reason::NeedsSignIn(words) if !takes_basic(words) => write!(
                formatter,
                "The proxy {address} wants a kind of sign-in that Sanderling does not have yet."
            ),
            Reason::NeedsSignIn(_) => {
                write!(formatter, "The proxy {address} asks for a name and a password.")
            },
            Reason::Refused(answer) => write!(
                formatter,
                "The proxy {address} could not connect to the site ({answer})."
            ),
        }
    }
}

/// Whether a proxy that says this takes a name and a password as they are.
pub(crate) fn takes_basic(words: &str) -> bool {
    words.is_empty() ||
        words
            .split([' ', ','])
            .any(|word| word.eq_ignore_ascii_case("basic"))
}

impl std::error::Error for Failure {}

/// Finds out whether a proxy is the cause of an error.
pub(crate) fn failure_in<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Failure> {
    let mut error = Some(error);
    while let Some(this) = error {
        if let Some(failure) = this.downcast_ref::<Failure>() {
            return Some(failure);
        }
        error = this.source();
    }
    None
}

/// Tells the embedder.
pub(crate) fn note_failure(failure: &Failure) {
    if !matches!(failure.reason, Reason::NeedsSignIn(_)) &&
        let Some(chooser) = chooser()
    {
        chooser.failed(&failure.server);
    }
}

/// The same, and lets the others go first for a while if it could not be reached.
pub(crate) fn remember_failure(failure: &Failure) {
    if failure.reason == Reason::Unreachable {
        FAILED.lock().insert(failure.server.clone(), Instant::now());
    }
    note_failure(failure);
}

/// A connection to a site or to a proxy.
pub struct ProxyStream {
    inner: Inner,
    /// The proxy that gets whole requests over it, and not through a tunnel.
    taker: Option<Server>,
    /// The name of the host, if it leads into the local network.
    local_name: Option<String>,
}

enum Inner {
    Plain(TcpStream),
    Encrypted(Box<TlsStream<TcpStream>>),
}

impl ProxyStream {
    pub(crate) fn direct(stream: TcpStream, local_name: Option<String>) -> Self {
        Self {
            inner: Inner::Plain(stream),
            taker: None,
            local_name,
        }
    }

    fn has_moved(&self) -> bool {
        self.local_name.as_deref().is_some_and(has_moved)
    }

    fn stream(self: Pin<&mut Self>) -> Pin<&mut (dyn Both + Unpin)> {
        match &mut self.get_mut().inner {
            Inner::Plain(stream) => Pin::new(stream as &mut (dyn Both + Unpin)),
            Inner::Encrypted(stream) => Pin::new(&mut **stream as &mut (dyn Both + Unpin)),
        }
    }
}

trait Both: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> Both for T {}

impl AsyncRead for ProxyStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.has_moved() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        self.stream().poll_read(context, buffer)
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        // As if the server had closed it, so that the request is sent again over a new one.
        if self.has_moved() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        self.stream().poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream().poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream().poll_shutdown(context)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.has_moved() {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        self.stream().poll_write_vectored(context, buffers)
    }

    fn is_write_vectored(&self) -> bool {
        match &self.inner {
            Inner::Plain(stream) => stream.is_write_vectored(),
            Inner::Encrypted(stream) => stream.is_write_vectored(),
        }
    }
}

impl Connection for ProxyStream {
    fn connected(&self) -> Connected {
        let connected = match &self.inner {
            Inner::Plain(stream) => stream.connected(),
            Inner::Encrypted(_) => Connected::new(),
        };
        match &self.taker {
            // Each response then says which proxy it came from.
            Some(server) => connected.proxy(true).extra(server.clone()),
            None => connected,
        }
    }
}

/// Connects to a site through a proxy. `host` has no brackets. With `takes_requests` the site is
/// not encrypted, and a proxy for HTTP gets the requests themselves.
pub(crate) async fn connect(
    server: &Server,
    host: &str,
    port: u16,
    takes_requests: bool,
    tls_config: &TlsConfig,
) -> Result<ProxyStream, Failure> {
    let result = match reach(server).await {
        Ok(stream) => {
            let known = credentials(server);
            pass_through(server, stream, (host, port), takes_requests, tls_config, known).await
        },
        Err(failure) => Err(failure),
    };
    if matches!(&result, Err(failure) if failure.reason == Reason::Unreachable) {
        FAILED.lock().insert(server.clone(), Instant::now());
    }
    result
}

/// Connects to a proxy itself.
pub(crate) async fn reach(server: &Server) -> Result<TcpStream, Failure> {
    let reach = async {
        // Whoever has set the proxy has chosen where it is, so it may be in the local network.
        let stream = TcpStream::connect((&*server.host, server.port)).await?;
        stream.set_nodelay(true)?;
        Ok::<_, io::Error>(stream)
    };
    let limit = Duration::from_secs(servo_config::pref!(network_connection_timeout));
    let Ok(Ok(stream)) = timeout(limit, reach).await else {
        return Err(Failure {
            server: server.clone(),
            reason: Reason::Unreachable,
        });
    };
    FAILED.lock().remove(server);
    Ok(stream)
}

/// Agrees with a proxy on the way to a site, over a connection to it.
pub(crate) async fn pass_through(
    server: &Server,
    stream: TcpStream,
    (host, port): (&str, u16),
    takes_requests: bool,
    tls_config: &TlsConfig,
    known: Option<Credentials>,
) -> Result<ProxyStream, Failure> {
    let fail = |reason| Failure {
        server: server.clone(),
        reason,
    };
    let encrypt = async {
        if server.kind != Kind::Https {
            return Ok(Inner::Plain(stream));
        }
        let mut tls_config = tls_config.clone();
        tls_config.alpn_protocols.clear();
        let name = ServerName::try_from(server.host.clone()).map_err(io::Error::other)?;
        let connector = TlsConnector::from(Arc::new(tls_config));
        let stream = connector.connect(name, stream).await?;
        Ok::<_, io::Error>(Inner::Encrypted(Box::new(stream)))
    };
    let limit = Duration::from_secs(servo_config::pref!(network_connection_timeout));
    let inner = match timeout(limit, encrypt).await {
        Ok(Ok(inner)) => inner,
        _ => return Err(fail(Reason::Unreachable)),
    };
    let mut stream = ProxyStream { inner, taker: None, local_name: None };
    if takes_requests && server.takes_requests() {
        stream.taker = Some(server.clone());
        return Ok(stream);
    }
    let agree = async {
        match server.kind {
            Kind::Http | Kind::Https => tunnel(&mut stream, host, port, known.as_ref()).await,
            Kind::Socks4 => socks4(&mut stream, host, port, known.as_ref()).await,
            Kind::Socks5 => socks5(&mut stream, host, port, known.as_ref()).await,
        }
    };
    match timeout(CONNECT_LIMIT, agree).await {
        Ok(Ok(Ok(()))) => Ok(stream),
        Ok(Ok(Err(reason))) => Err(fail(reason)),
        Ok(Err(error)) => Err(fail(Reason::Refused(match error.kind() {
            io::ErrorKind::UnexpectedEof => "it ended the connection".into(),
            _ => error.to_string(),
        }))),
        Err(_) => Err(fail(Reason::Refused("no answer in time".into()))),
    }
}

type Agreement = io::Result<Result<(), Reason>>;

fn refused(answer: impl Into<String>) -> Agreement {
    Ok(Err(Reason::Refused(answer.into())))
}

/// `CONNECT`, <https://www.rfc-editor.org/rfc/rfc9110#name-connect>.
async fn tunnel<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
    port: u16,
    credentials: Option<&Credentials>,
) -> Agreement {
    let site = match host.contains(':') {
        true => format!("[{host}]:{port}"),
        false => format!("{host}:{port}"),
    };
    let mut request = format!("CONNECT {site} HTTP/1.1\r\nHost: {site}\r\nProxy-Connection: keep-alive\r\n");
    if let Some(value) = credentials.and_then(basic) {
        let value = value.to_str().unwrap_or_default();
        request.push_str(&format!("Proxy-Authorization: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    // What comes after the empty line is from the site.
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") && !answer.ends_with(b"\n\n") {
        if answer.len() == LONGEST_ANSWER {
            return refused("its answer is too long");
        }
        answer.push(stream.read_u8().await?);
    }
    let answer = String::from_utf8_lossy(&answer);
    let mut words = answer.lines().next().unwrap_or_default().splitn(3, ' ');
    let is_http = words.next().is_some_and(|word| word.starts_with("HTTP/"));
    let status = words.next().and_then(|word| word.parse::<u16>().ok());
    match status {
        Some(200..300) if is_http => Ok(Ok(())),
        Some(407) if is_http => {
            // The best one, if there are several.
            let mut words = answer.lines().filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("proxy-authenticate").then(|| value.trim())
            });
            let first = words.clone().next().unwrap_or_default();
            let words = words.find(|words| takes_basic(words)).unwrap_or(first);
            Ok(Err(Reason::NeedsSignIn(words.to_owned())))
        },
        // Its own words could say anything.
        Some(status) if is_http => refused(format!("error {status}")),
        _ => refused("it does not speak HTTP"),
    }
}

/// SOCKS 4, with the extension 4a: the proxy looks up the name.
async fn socks4<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
    port: u16,
    credentials: Option<&Credentials>,
) -> Agreement {
    let address = match host.parse() {
        Ok(IpAddr::V4(address)) => Some(address),
        Ok(IpAddr::V6(_)) => return refused("SOCKS 4 has no IPv6"),
        Err(_) => None,
    };
    let mut request = vec![4, 1];
    request.extend(port.to_be_bytes());
    // An impossible address says that there is a name.
    request.extend(address.map_or([0, 0, 0, 1], |address| address.octets()));
    if let Some((name, _)) = credentials {
        request.extend(name.bytes().filter(|byte| *byte != 0));
    }
    request.push(0);
    if address.is_none() {
        request.extend(host.bytes());
        request.push(0);
    }
    stream.write_all(&request).await?;
    stream.flush().await?;
    let mut answer = [0; 8];
    stream.read_exact(&mut answer).await?;
    match answer {
        [0, 90, ..] => Ok(Ok(())),
        [0, 92 | 93, ..] => Ok(Err(Reason::NeedsSignIn(String::new()))),
        [0, code, ..] => refused(format!("error {code}")),
        _ => refused("it does not speak SOCKS 4"),
    }
}

/// SOCKS 5, <https://www.rfc-editor.org/rfc/rfc1928>, with a name and a password as in RFC 1929. The
/// proxy looks up the name of the site, so that nobody else learns it.
async fn socks5<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
    port: u16,
    credentials: Option<&Credentials>,
) -> Agreement {
    const NOT_SOCKS: &str = "it does not speak SOCKS 5";
    const NOTHING: u8 = 0;
    const PASSWORD: u8 = 2;
    let methods: &[u8] = match credentials {
        Some(_) => &[5, 2, NOTHING, PASSWORD],
        None => &[5, 1, NOTHING],
    };
    stream.write_all(methods).await?;
    stream.flush().await?;
    let mut answer = [0; 2];
    stream.read_exact(&mut answer).await?;
    match (answer, credentials) {
        ([5, NOTHING], _) => {},
        ([5, PASSWORD], Some((name, password))) => {
            let mut request = vec![1];
            for text in [name, password] {
                let Ok(length) = u8::try_from(text.len()) else {
                    return Ok(Err(Reason::NeedsSignIn(String::new())));
                };
                request.push(length);
                request.extend(text.bytes());
            }
            stream.write_all(&request).await?;
            stream.flush().await?;
            stream.read_exact(&mut answer).await?;
            if answer[1] != 0 {
                return Ok(Err(Reason::NeedsSignIn(String::new())));
            }
        },
        ([5, _], _) => return Ok(Err(Reason::NeedsSignIn(String::new()))),
        _ => return refused(NOT_SOCKS),
    }
    let mut request = vec![5, 1, 0];
    match host.parse() {
        Ok(IpAddr::V4(address)) => {
            request.push(1);
            request.extend(address.octets());
        },
        Ok(IpAddr::V6(address)) => {
            request.push(4);
            request.extend(address.octets());
        },
        Err(_) => {
            let Ok(length) = u8::try_from(host.len()) else {
                return refused("the name of the site is too long");
            };
            request.extend([3, length]);
            request.extend(host.bytes());
        },
    }
    request.extend(port.to_be_bytes());
    stream.write_all(&request).await?;
    stream.flush().await?;
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).await?;
    let [5, code, _, kind] = answer else {
        return refused(NOT_SOCKS);
    };
    if code != 0 {
        return refused(match code {
            2 => "it does not allow it".into(),
            3 => "the network cannot be reached".into(),
            4 => "the site cannot be reached".into(),
            5 => "the site does not accept connections".into(),
            6 => "the site does not answer".into(),
            code => format!("error {code}"),
        });
    }
    // Where the connection comes from, and a port.
    let length = match kind {
        1 => 4,
        4 => 16,
        3 => usize::from(stream.read_u8().await?),
        _ => return refused(NOT_SOCKS),
    };
    stream.read_exact(&mut vec![0; length + 2]).await?;
    Ok(Ok(()))
}

/// Fixed proxies, by the scheme of the address, with exceptions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    pub http: Option<Routes>,
    pub https: Option<Routes>,
    /// For what has none of its own.
    pub other: Option<Routes>,
    /// What does not go through a proxy.
    pub bypass: Vec<Bypass>,
}

impl Rules {
    /// One proxy for everything.
    pub fn single(server: Server) -> Self {
        Self {
            other: Some(Arc::new([Route::Through(server)])),
            ..Self::default()
        }
    }

    /// From variables such as `http_proxy`, `https_proxy`, `all_proxy` and `no_proxy`. As in curl,
    /// `all` is for what has no proxy of its own.
    pub fn from_variables(http: &str, https: &str, all: &str, exceptions: &str) -> Self {
        let own_or_all = |own: &str| if own.trim().is_empty() { all } else { own }.to_owned();
        let read = |text: &str| {
            let server = Server::parse(text, Kind::Http)?;
            // These may have a name and a password.
            if let Ok(url) = Url::parse(text) &&
                !url.username().is_empty()
            {
                let decode = |text: &str| {
                    percent_encoding::percent_decode_str(text)
                        .decode_utf8_lossy()
                        .into_owned()
                };
                let password = decode(url.password().unwrap_or_default());
                set_credentials(&server, Some((decode(url.username()), password)));
            }
            Some(Arc::new([Route::Through(server)]) as Routes)
        };
        Self {
            http: read(&own_or_all(http)),
            https: read(&own_or_all(https)),
            other: None,
            bypass: Bypass::parse_names(exceptions.split(',')),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.http.is_none() && self.https.is_none() && self.other.is_none()
    }

    pub fn routes(&self, url: &Url) -> Routes {
        if self.is_empty() || self.is_exception(url) {
            return direct();
        }
        let own = match url.scheme() {
            "http" => [&self.http, &self.other, &None],
            "https" => [&self.https, &self.other, &None],
            // As in Chrome: a proxy for everything first, as many do not let WebSockets through
            // otherwise.
            "ws" | "wss" => [&self.other, &self.https, &self.http],
            _ => return direct(),
        };
        own.into_iter().flatten().next().cloned().unwrap_or_else(direct)
    }

    fn is_exception(&self, url: &Url) -> bool {
        let reaches_itself = self.bypass.contains(&Bypass::NotItself);
        !reaches_itself && is_itself(url) || self.bypass.iter().any(|bypass| bypass.fits(url))
    }
}

/// Whether an address is of this computer, which a proxy would take for its own.
pub fn is_itself(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        },
        Some(Host::Ipv4(address)) => address.is_loopback() || address.is_link_local(),
        Some(Host::Ipv6(address)) => address.is_loopback() || address.is_unicast_link_local(),
        // `Url` does not know the hosts of all schemes.
        None => false,
    }
}

/// An entry of a list of exceptions, as Chrome and Windows have it.
#[derive(Clone, Debug, PartialEq)]
pub enum Bypass {
    /// `<local>`: names without a dot.
    Local,
    /// `<-loopback>`: this computer goes through the proxy too.
    NotItself,
    Network { address: IpAddr, bits: u8 },
    Name {
        scheme: Option<String>,
        /// `*` stands for any text.
        pattern: String,
        port: Option<u16>,
    },
}

impl Bypass {
    /// A list where a name stands for all below it too, as in `no_proxy` and on Linux desktops.
    pub fn parse_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<Self> {
        let mut list = Vec::new();
        for text in names.map(str::trim).filter(|text| !text.is_empty()) {
            if text.parse::<IpAddr>().is_ok() || text.contains('/') {
                list.extend(Self::parse(text));
                continue;
            }
            match text.trim_start_matches('*').trim_start_matches('.') {
                "" => list.extend(Self::parse("*")),
                name => {
                    list.extend(Self::parse(name));
                    list.extend(Self::parse(&format!("*.{name}")));
                },
            }
        }
        list
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        match text.as_str() {
            "" => return None,
            "<local>" => return Some(Self::Local),
            "<-loopback>" => return Some(Self::NotItself),
            _ => {},
        }
        let (scheme, rest) = match text.split_once("://") {
            Some((scheme, rest)) => (Some(scheme.to_owned()), rest),
            None => (None, &*text),
        };
        if scheme.is_none() && let Some((address, bits)) = rest.split_once('/') &&
            let Ok(address) = address.trim_matches(['[', ']']).parse::<IpAddr>()
        {
            let bits = bits.parse().ok()?;
            let most = if address.is_ipv4() { 32 } else { 128 };
            return (bits <= most).then_some(Self::Network { address, bits });
        }
        let rest = rest.trim_end_matches('/');
        let (host, port) = split_port(rest);
        let port = match port {
            None | Some("*") => None,
            Some(port) => Some(port.parse().ok()?),
        };
        let host = host.trim_matches(['[', ']']);
        let pattern = match host.parse::<Ipv6Addr>() {
            // There is more than one way to write it.
            Ok(address) => address.to_string(),
            Err(_) if host.starts_with('.') => format!("*{host}"),
            Err(_) => host.to_owned(),
        };
        (!pattern.is_empty()).then_some(Self::Name {
            scheme,
            pattern,
            port,
        })
    }

    fn fits(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        let host = host.trim_matches(['[', ']']);
        match self {
            Self::NotItself => false,
            Self::Local => !host.contains(['.', ':']),
            Self::Network { address, bits } => match (host.parse::<IpAddr>(), address) {
                (Ok(IpAddr::V4(host)), IpAddr::V4(network)) => {
                    let mask = u32::MAX.checked_shl(32 - u32::from(*bits)).unwrap_or(0);
                    host.to_bits() & mask == network.to_bits() & mask
                },
                (Ok(IpAddr::V6(host)), IpAddr::V6(network)) => {
                    let mask = u128::MAX.checked_shl(128 - u32::from(*bits)).unwrap_or(0);
                    host.to_bits() & mask == network.to_bits() & mask
                },
                _ => false,
            },
            Self::Name {
                scheme,
                pattern,
                port,
            } => {
                scheme.as_ref().is_none_or(|scheme| scheme == url.scheme()) &&
                    port.is_none_or(|port| url.port_or_known_default() == Some(port)) &&
                    fits_pattern(host.trim_end_matches('.'), pattern)
            },
        }
    }
}

fn fits_pattern(text: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(place) = rest.find(part) else {
            return false;
        };
        rest = &rest[place + part.len()..];
    }
    rest.ends_with(last)
}
