/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::convert::TryFrom;
use std::error::Error;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use std::{fmt, io};

use futures::task::{Context, Poll};
use futures::{Future, TryFutureExt};
use http::uri::{Authority, Uri as Destination};
use http_body_util::{BodyExt, Empty, Full};
use http_body_util::combinators::BoxBody;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::rt::Executor;
use hyper_rustls::{HttpsConnector as HyperRustlsHttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::{Client, Error as ClientError};
use hyper_util::client::legacy::connect::{
    Connected, Connection, HttpConnector as HyperHttpConnector,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use log::warn;
use net_traits::NetworkError;
use parking_lot::Mutex;
use rustls::client::danger::ServerCertVerifier;
use rustls::client::{ClientConnection, EchStatus};
use rustls::crypto::CryptoProvider;
use rustls::{CipherSuite, ClientConfig, NamedGroup, ProtocolVersion};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use servo_config::pref;
use tokio::net::TcpStream;
use tower::Service;

use crate::apart::{self, Door};
use crate::async_runtime::spawn_task;
use crate::decoder::Decoder;
use crate::hosts::replace_host;
use crate::preconnect::{EarlyConnector, companion};
use crate::proxy::{self, Failure, ProxyStream, Route, Routes};
use crate::inspector::Meter;
use crate::request_filter::{Resolver, leads_here};

pub const BUF_SIZE: usize = 32768;

/// ALPN identifier for HTTP/2 (RFC 7540 §3.1).
pub const ALPN_H2: &str = "h2";

const HTTP2_MAX_HEADER_LIST_SIZE: u32 = 64 * 1024;

#[derive(Clone)]
pub struct ServoHttpConnector {
    // Sanderling: with a resolver that asks the embedder's filter.
    inner: HyperHttpConnector<Resolver>,
}

impl ServoHttpConnector {
    pub(crate) fn new() -> ServoHttpConnector {
        let mut inner = HyperHttpConnector::new_with_resolver(Resolver::new());
        inner.enforce_http(false);
        // Changed for Sanderling: small requests must not wait for the answer to earlier ones.
        inner.set_nodelay(true);
        inner.set_happy_eyeballs_timeout(None);
        inner.set_connect_timeout(Some(Duration::from_secs(pref!(network_connection_timeout))));
        ServoHttpConnector { inner }
    }
}

impl Service<Destination> for ServoHttpConnector {
    type Error = ConnectionError;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<TokioIo<TcpStream>, ConnectionError>> + Send>>;
    type Response = TokioIo<TcpStream>;

    fn call(&mut self, dest: Destination) -> Self::Future {
        // Perform host replacement when making the actual TCP connection.
        let mut new_dest = dest.clone();
        let mut parts = dest.into_parts();

        if let Some(auth) = parts.authority {
            let host = auth.host();
            let host = replace_host(host);

            let authority = if let Some(port) = auth.port() {
                format!("{}:{}", host, port.as_str())
            } else {
                (*host).to_string()
            };

            if let Ok(authority) = Authority::from_maybe_shared(authority) {
                parts.authority = Some(authority);
                if let Ok(dest) = Destination::from_parts(parts) {
                    new_dest = dest
                }
            }
        }

        Box::pin(
            self.inner
                .call(new_dest)
                .map_err(|error| ConnectionError::HttpError(BoxError::from(error))),
        )
    }

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Ok(()).into()
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub struct InstrumentedConnector<T> {
    inner: HyperRustlsHttpsConnector<T>,
}

impl<T> InstrumentedConnector<T> {
    fn new(inner: HyperRustlsHttpsConnector<T>) -> Self {
        Self { inner }
    }
}

impl<T> From<HyperRustlsHttpsConnector<T>> for InstrumentedConnector<T> {
    fn from(inner: HyperRustlsHttpsConnector<T>) -> Self {
        Self::new(inner)
    }
}

pub struct InstrumentedStream<T> {
    inner: MaybeHttpsStream<T>,
    tls_info: RefCell<Option<TlsHandshakeInfo>>,
    /// Sanderling: when it was made.
    since: Instant,
}

impl<T: Unpin> Unpin for InstrumentedStream<T> {}

impl<T> fmt::Debug for InstrumentedStream<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstrumentedStream")
            .field("tls_info", &self.tls_info)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct TlsHandshakeInfo {
    pub protocol_version: Option<ProtocolVersion>,
    pub cipher_suite: Option<CipherSuite>,
    pub kea_group_name: Option<NamedGroup>,
    pub signature_scheme_name: Option<String>,
    pub alpn_protocol: Option<String>,
    pub certificate_chain_der: Vec<Vec<u8>>,
    pub used_ech: bool,
}

impl TlsHandshakeInfo {
    fn from_connection(conn: &ClientConnection) -> Self {
        let protocol_version = conn.protocol_version();
        let cipher_suite = conn.negotiated_cipher_suite().map(|suite| suite.suite());
        let kea_group_name = conn
            .negotiated_key_exchange_group()
            .map(|group| group.name());
        let certificate_chain_der = conn
            .peer_certificates()
            .map(|certs| certs.iter().map(|cert| cert.as_ref().to_vec()).collect())
            .unwrap_or_default();
        let alpn_protocol = conn
            .alpn_protocol()
            .map(|proto| String::from_utf8_lossy(proto).into_owned());
        let used_ech = matches!(conn.ech_status(), EchStatus::Accepted);

        Self {
            protocol_version,
            cipher_suite,
            kea_group_name,
            signature_scheme_name: None,
            alpn_protocol,
            certificate_chain_der,
            used_ech,
        }
    }
}

impl<T> InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn from_maybe_https_stream(stream: MaybeHttpsStream<T>) -> Self {
        match stream {
            MaybeHttpsStream::Http(inner) => Self {
                inner: MaybeHttpsStream::Http(inner),
                tls_info: RefCell::new(None),
                since: Instant::now(),
            },
            MaybeHttpsStream::Https(tls_stream) => {
                let (_tcp, tls) = tls_stream.inner().get_ref();
                let tls_info = TlsHandshakeInfo::from_connection(tls);

                Self {
                    inner: MaybeHttpsStream::Https(tls_stream),
                    tls_info: RefCell::new(Some(tls_info)),
                    since: Instant::now(),
                }
            },
        }
    }
}

impl<T> InstrumentedStream<T> {
    pub(crate) fn is_http2(&self) -> bool {
        match &self.inner {
            MaybeHttpsStream::Http(_) => false,
            MaybeHttpsStream::Https(stream) => {
                stream.inner().get_ref().1.alpn_protocol() == Some(ALPN_H2.as_bytes())
            },
        }
    }
}

impl<T> Connection for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn connected(&self) -> Connected {
        let connected = match &self.inner {
            MaybeHttpsStream::Http(stream) => stream.connected(),
            MaybeHttpsStream::Https(stream) => {
                let (tcp, tls) = stream.inner().get_ref();
                if tls.alpn_protocol() == Some(ALPN_H2.as_bytes()) {
                    tcp.inner().connected().negotiated_h2()
                } else {
                    tcp.inner().connected()
                }
            },
        };
        let connected = connected.extra(ConnectedSince(self.since));
        if let Some(info) = self.tls_info.borrow_mut().take() {
            connected.extra(info)
        } else {
            connected
        }
    }
}

impl<T> hyper::rt::Read for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<T> hyper::rt::Write for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_write_vectored(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<Result<usize, io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }
}

impl<T> Service<Destination> for InstrumentedConnector<T>
where
    T: Service<Destination>,
    T::Response: Connection + hyper::rt::Read + hyper::rt::Write + Send + Unpin + 'static,
    T::Future: Send + 'static,
    T::Error: Into<BoxError>,
{
    type Error = BoxError;
    type Future = std::pin::Pin<
        Box<dyn Future<Output = Result<InstrumentedStream<T::Response>, BoxError>> + Send>,
    >;
    type Response = InstrumentedStream<T::Response>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, dst: Destination) -> Self::Future {
        let future = self.inner.call(dst);
        Box::pin(async move {
            let stream = future.await.map_err(|error| -> BoxError { error })?;
            Ok(InstrumentedStream::from_maybe_https_stream(stream))
        })
    }
}

pub type Connector = InstrumentedConnector<ServoHttpConnector>;
pub type TlsConfig = ClientConfig;

/// How many errors can wait for the person at the same time.
const MOST_REFUSED: usize = 50;

#[derive(Clone, Debug, Default)]
struct CertificateErrorOverrideManagerInternal {
    /// A mapping of certificates and their hosts, which have seen certificate errors.
    /// This is used to later create an override in this [CertificateErrorOverrideManager].
    certificates_failing_to_verify: HashMap<ServerName<'static>, CertificateDer<'static>>,
    /// Sanderling: those that pages have told the person about, with their secrets and hosts.
    refused: VecDeque<(String, String, CertificateDer<'static>)>,
    /// Certificates that should be accepted despite encountering verification errors, each only
    /// from the host that the person has seen the error for. Whoever has the key of a certificate
    /// that is allowed for one site must not be able to pose as another.
    overrides: Vec<(ServerName<'static>, CertificateDer<'static>)>,
}

/// This data structure is used to track certificate verification errors and overrides.
/// It tracks:
///  - A list of [Certificate]s with verification errors mapped by their [ServerName]
///  - A list of [Certificate]s for which to ignore verification errors.
#[derive(Clone, Debug, Default)]
pub struct CertificateErrorOverrideManager(Arc<Mutex<CertificateErrorOverrideManagerInternal>>);

impl CertificateErrorOverrideManager {
    pub fn new() -> Self {
        Self(Default::default())
    }

    /// Accepts a certificate from this host from now on, although there are validation errors.
    pub fn add_override(&self, host: &str, certificate: &CertificateDer<'static>) {
        let Ok(name) = ServerName::try_from(host) else {
            return;
        };
        net_traits::doubted_sites::note(host);
        let new = (name.to_owned(), certificate.clone());
        let overrides = &mut self.0.lock().overrides;
        if !overrides.contains(&new) {
            overrides.push(new);
        }
    }

    /// Remembers a certificate that the person hears about, and returns a secret. Whoever has that
    /// can have this certificate accepted from this host, once. Only the page with the error gets
    /// it, which can be in another process that must not be able to allow anything else.
    pub(crate) fn refuse(&self, host: &str, certificate: Vec<u8>) -> String {
        let mut secret = [0; 16];
        rand::fill(&mut secret);
        let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        let refused = &mut self.0.lock().refused;
        if refused.len() >= MOST_REFUSED {
            refused.pop_front();
        }
        refused.push_back((secret.clone(), host.to_owned(), certificate.into()));
        secret
    }

    /// Accepts what [`Self::refuse`] gave this secret for. Returns whether there was something.
    pub(crate) fn allow_refused(&self, secret: &str) -> bool {
        let refused = {
            let refused = &mut self.0.lock().refused;
            let index = refused.iter().position(|(other, ..)| other == secret);
            index.and_then(|index| refused.remove(index))
        };
        let Some((_, host, certificate)) = refused else {
            return false;
        };
        self.add_override(&host, &certificate);
        true
    }

    /// Given the a string representation of a sever host name, remove information about
    /// a [Certificate] with verification errors. If a certificate with
    /// verification errors was found, return it, otherwise None.
    pub(crate) fn remove_certificate_failing_verification(
        &self,
        host: &str,
    ) -> Option<CertificateDer<'static>> {
        let server_name = match ServerName::try_from(host) {
            Ok(name) => name.to_owned(),
            Err(error) => {
                warn!("Could not convert host string into RustTLS ServerName: {error:?}");
                return None;
            },
        };
        self.0
            .lock()
            .certificates_failing_to_verify
            .remove(&server_name)
    }
}

#[derive(Clone, Debug, Default)]
pub enum CACertificates<'de> {
    #[default]
    Default,
    Override(Vec<CertificateDer<'de>>),
}

/// Create a [TlsConfig] to use for managing a HTTP connection. This currently creates
/// a rustls [ClientConfig].
///
/// FIXME: The `ignore_certificate_errors` argument ignores all certificate errors. This
/// is used when running the WPT tests, because rustls currently rejects the WPT certificiate.
/// See <https://github.com/servo/servo/issues/30080>
#[servo_tracing::instrument(skip_all)]
pub fn create_tls_config(
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    override_manager: CertificateErrorOverrideManager,
) -> TlsConfig {
    // `ClientConfig::builder` needs the default provider.
    LazyLock::force(&CRYPTO_PROVIDER_CACHE);
    let verifier = CertificateVerificationOverrideVerifier::new(
        ca_certificates,
        ignore_certificate_errors,
        override_manager,
    );
    // TODO: After <https://github.com/rustls/rustls-platform-verifier/pull/204> is merged,
    // `dangerous` can be removed.
    rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth()
}

#[derive(Clone)]
struct TokioExecutor {}

impl<F> Executor<F> for TokioExecutor
where
    F: Future<Output = ()> + 'static + std::marker::Send,
{
    fn execute(&self, fut: F) {
        spawn_task(fut);
    }
}

pub(crate) fn crypto_provider() -> Arc<CryptoProvider> {
    CRYPTO_PROVIDER_CACHE.clone()
}

static CRYPTO_PROVIDER_CACHE: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    // The browser has done this already, most tests have not.
    let _ = sanderling_crypto::provider().install_default();
    CryptoProvider::get_default()
        .cloned()
        .expect("there is one now")
});

/// A cache for the default rustls platform verifier.
///
/// Instantiating a new verifier can be expensive, since it can read through all certificates:
/// <https://github.com/rustls/rustls-platform-verifier/blob/996b1c903491641b17b3c9afb65d1352f6fc6b76/rustls-platform-verifier/src/verification/others.rs#L92>
static RUSTLS_PLATFORM_VERIFIER_CACHE: LazyLock<Arc<rustls_platform_verifier::Verifier>> =
    LazyLock::new(|| {
        Arc::new(
            rustls_platform_verifier::Verifier::new(CRYPTO_PROVIDER_CACHE.clone())
                .expect("Could not initialize platform certificate verifier"),
        )
    });

/// Prewarm the TLS stack to speed up the first connection
///
/// Servo did this for aws_lc_rs, which gathered entropy for 30 to 50 ms first. Without this the
/// provider would be set up much later, on a tokio runtime thread.
#[inline]
pub fn prewarm_tls() {
    #[servo_tracing::instrument]
    fn prewarm_tls_impl() {
        let mut sink = [0u8; 32];
        // The first access can be slow, if the provider needs to gather entropy.
        let _ = CRYPTO_PROVIDER_CACHE.secure_random.fill(&mut sink);
        // Note: We don't need to explicitly force initialize RUSTLS_PLATFORM_VERIFIER_CACHE,
        // since the resource manager thread will do that during startup.
    }

    if let Err(error) = std::thread::Builder::new()
        .name("Net-TLS-prewarm".into())
        .spawn(prewarm_tls_impl)
    {
        warn!("Failed to spawn thread to prewarm TLS: {error:?}");
    }
}

#[derive(Debug)]
pub(crate) struct CertificateVerificationOverrideVerifier {
    main_verifier: Arc<dyn ServerCertVerifier>,
    ignore_certificate_errors: bool,
    override_manager: CertificateErrorOverrideManager,
}

impl CertificateVerificationOverrideVerifier {
    pub(crate) fn new(
        ca_certficates: CACertificates<'static>,
        ignore_certificate_errors: bool,
        override_manager: CertificateErrorOverrideManager,
    ) -> Self {
        // From <https://github.com/rustls/rustls-platform-verifier/blob/main/README.md>:
        // > Some manual setup is required, outside of cargo, to use this crate on
        // > Android. In order to use Android's certificate verifier, the crate needs to
        // > call into the JVM. A small Kotlin component must be included in your app's
        // > build to support rustls-platform-verifier.
        //
        // Since we cannot count on embedders to do this setup, just stick with webpki roots
        // on Android.
        let use_webpki_roots = cfg!(target_os = "android") || pref!(network_use_webpki_roots);
        let main_verifier = if !use_webpki_roots {
            let verifier = match ca_certficates {
                CACertificates::Default => RUSTLS_PLATFORM_VERIFIER_CACHE.clone(),
                // Android doesn't support `Verifier::new_with_extra_roots`, but currently Android
                // never uses the platform verifier at all.
                CACertificates::Override(_certificates) => {
                    #[cfg(target_os = "android")]
                    unreachable!("Android should always use the WebPKI verifier.");
                    #[cfg(not(target_os = "android"))]
                    {
                        let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(
                            _certificates,
                            CRYPTO_PROVIDER_CACHE.clone(),
                        )
                        .expect("Could not initialize platform certificate verifier");
                        Arc::new(verifier)
                    }
                },
            };
            verifier as Arc<dyn ServerCertVerifier>
        } else {
            let mut root_store =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            match ca_certficates {
                CACertificates::Default => {},
                CACertificates::Override(certificates) => {
                    for certificate in certificates {
                        if root_store.add(certificate).is_err() {
                            log::error!("Could not add an override certificate.");
                        }
                    }
                },
            }
            rustls::client::WebPkiServerVerifier::builder(root_store.into())
                .build()
                .expect("Could not initialize platform certificate verifier.")
                as Arc<dyn ServerCertVerifier>
        };

        Self {
            main_verifier,
            ignore_certificate_errors,
            override_manager,
        }
    }
}

impl rustls::client::danger::ServerCertVerifier for CertificateVerificationOverrideVerifier {
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.main_verifier
            .verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.main_verifier
            .verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.main_verifier.supported_verify_schemes()
    }

    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let error = match self.main_verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };

        if self.ignore_certificate_errors {
            warn!("Ignoring certficate error: {error:?}");
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        // If there's an override for this certificate and host, just accept it.
        for (name, certificate) in &self.override_manager.0.lock().overrides {
            if end_entity == certificate && server_name == name {
                return Ok(rustls::client::danger::ServerCertVerified::assertion());
            }
        }
        self.override_manager
            .0
            .lock()
            .certificates_failing_to_verify
            .insert(server_name.to_owned(), end_entity.clone().into_owned());
        Err(error)
    }
}

pub type BoxedBody = BoxBody<Bytes, hyper::Error>;

#[derive(Debug)]
/// The error type for the MaybeProxyConnector
pub enum ConnectionError {
    HttpError(BoxError),
    ProxyError(Failure),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ConnectionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ConnectionError::HttpError(error) => error.source(),
            ConnectionError::ProxyError(failure) => Some(failure),
        }
    }
}

/// Connects to a site directly or through a proxy. Changed for Sanderling: with one way, or several to
/// try in turn, see proxy.rs. Servo asked for a tunnel also to unencrypted sites, which most proxies
/// refuse.
#[derive(Clone)]
pub struct ProxyConnector {
    /// Makes direct connections.
    client: ServoHttpConnector,
    routes: Routes,
    /// For proxies that encrypt what goes to themselves.
    tls_config: TlsConfig,
    /// In a process that cannot connect to anything itself.
    door: Option<Door>,
}

impl ProxyConnector {
    /// For one connection that nothing else uses.
    pub(crate) fn alone(routes: Routes, tls_config: TlsConfig) -> Self {
        Self {
            client: ServoHttpConnector::new(),
            routes,
            tls_config,
            door: None,
        }
    }
}

impl Service<Destination> for ProxyConnector {
    type Error = ConnectionError;
    type Future = std::pin::Pin<
        Box<dyn Future<Output = Result<TokioIo<ProxyStream>, ConnectionError>> + Send>,
    >;
    type Response = TokioIo<ProxyStream>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.client.poll_ready(cx)
    }

    fn call(&mut self, req: Destination) -> Self::Future {
        let mut this = self.clone();
        Box::pin(async move {
            if let Some(door) = &this.door {
                let is_encrypted = req.scheme_str() == Some("https");
                let port = req.port_u16().unwrap_or(if is_encrypted { 443 } else { 80 });
                let host = req.host().unwrap_or_default().trim_matches(['[', ']']);
                let stream = door.connect(&this.routes, (host, port), !is_encrypted, &this.tls_config);
                return stream.await.map(TokioIo::new);
            }
            let mut failure = None;
            for route in proxy::in_order(&this.routes) {
                let server = match route {
                    Route::Direct => {
                        let host = req.host().unwrap_or_default().to_owned();
                        let stream = this.client.call(req).await?.into_inner();
                        let local_name = leads_here(&stream, &host).then_some(host);
                        return Ok(TokioIo::new(ProxyStream::direct(stream, local_name)));
                    },
                    Route::Through(server) => server,
                };
                let is_encrypted = req.scheme_str() == Some("https");
                let port = req.port_u16().unwrap_or(if is_encrypted { 443 } else { 80 });
                let host = req.host().unwrap_or_default().trim_matches(['[', ']']);
                match proxy::connect(&server, host, port, !is_encrypted, &this.tls_config).await {
                    Ok(stream) => return Ok(TokioIo::new(stream)),
                    Err(error) => {
                        proxy::note_failure(&error);
                        let is_gone = error.reason == proxy::Reason::Unreachable;
                        failure = Some(error);
                        // The others are for when this one is gone, not for what it does not allow.
                        if !is_gone {
                            break;
                        }
                    },
                }
            }
            Err(match failure {
                Some(failure) => ConnectionError::ProxyError(failure),
                None => ConnectionError::HttpError("there is no way to this site".into()),
            })
        })
    }
}

pub type ServoClient = Client<EarlyConnector, BoxedBody>;

/// Sanderling: a client for each way to the internet, so that no request takes a connection which was
/// made another way. Most people need only the direct one.
pub struct Clients {
    tls_config: TlsConfig,
    door: Option<Door>,
    direct: (ServoClient, EarlyConnector),
    /// The last one used is at the end.
    others: Mutex<Vec<(Routes, ServoClient, EarlyConnector)>>,
}

/// A script can choose a proxy for each site, but there are seldom more than a few ways.
const MOST_CLIENTS: usize = 16;

impl Clients {
    fn new(tls_config: TlsConfig) -> Self {
        Self::with_door(tls_config, None)
    }

    /// In a process that has to ask for its connections.
    pub(crate) fn apart(tls_config: TlsConfig, door: Door) -> Self {
        Self::with_door(tls_config, Some(door))
    }

    fn with_door(tls_config: TlsConfig, door: Option<Door>) -> Self {
        Self {
            direct: create_client(&tls_config, proxy::direct(), door.clone()),
            tls_config,
            door,
            others: Mutex::default(),
        }
    }

    fn get(&self, routes: &Routes) -> (ServoClient, EarlyConnector) {
        if **routes == [Route::Direct] {
            return self.direct.clone();
        }
        let mut others = self.others.lock();
        let known = others.iter().position(|(other, ..)| other == routes);
        let entry = match known {
            Some(index) => others.remove(index),
            None => {
                let (client, connector) = create_client(&self.tls_config, routes.clone(), self.door.clone());
                if others.len() == MOST_CLIENTS {
                    // What it is loading goes on.
                    others.remove(0);
                }
                (routes.clone(), client, connector)
            },
        };
        others.push(entry.clone());
        (entry.1, entry.2)
    }

    pub(crate) fn client(&self, routes: &Routes) -> ServoClient {
        self.get(routes).0
    }

    pub(crate) fn connector(&self, routes: &Routes) -> EarlyConnector {
        self.get(routes).1
    }
}

/// Sanderling: see [`InstrumentedStream::since`].
#[derive(Clone, Copy)]
struct ConnectedSince(Instant);

/// The longest body of a request that is kept to send it again.
const MOST_KEPT: u64 = 4 << 20;

/// Sanderling: sends a request, and again if its connection was an older one that the server has
/// closed. Servers close a connection that nobody has used for some seconds. They may do that while
/// the next request is on its way, and then nobody reads it. Other browsers send it again as well,
/// whatever its method, as long as no answer has come.
pub(crate) async fn send(
    client: &ServoClient,
    request: hyper::Request<BoxedBody>,
) -> Result<hyper::Response<Incoming>, ClientError> {
    let (head, body) = request.into_parts();
    let length = body.size_hint().exact();
    let Some(length) = length.filter(|length| *length <= MOST_KEPT) else {
        return client.request(hyper::Request::from_parts(head, body)).await;
    };
    let bytes = match body.collect().await {
        Ok(body) => body.to_bytes(),
        Err(_) => Bytes::new(),
    };
    if bytes.len() as u64 != length {
        // Its sender has stopped. The server must not take the next request for the rest of it.
        let body = BoxedBody::new(Stopped(length));
        return client.request(hyper::Request::from_parts(head, body)).await;
    }
    let make = || {
        let body = match length {
            0 => Empty::new().map_err(|error| match error {}).boxed(),
            _ => Full::new(bytes.clone()).map_err(|error| match error {}).boxed(),
        };
        hyper::Request::from_parts(head.clone(), body)
    };
    let mut tries = 0;
    loop {
        let begin = Instant::now();
        let error = match client.request(make()).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        tries += 1;
        if tries == MOST_TRIES || !was_closed_before(&error, begin) {
            return Err(error);
        }
    }
}

/// A body that ends before its length. hyper then ends the connection.
struct Stopped(u64);

impl Body for Stopped {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        Poll::Ready(None)
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0)
    }
}

/// A server can have closed several connections at once.
const MOST_TRIES: usize = 4;

/// Whether the connection was older than `begin` and ended without an answer.
fn was_closed_before(error: &ClientError, begin: Instant) -> bool {
    let Some(connected) = error.connect_info() else {
        return false;
    };
    let mut extensions = http::Extensions::new();
    connected.get_extras(&mut extensions);
    let is_older = extensions
        .get::<ConnectedSince>()
        .is_some_and(|ConnectedSince(since)| *since < begin);
    let mut cause = error.source();
    while let Some(error) = cause.filter(|_| is_older) {
        if error
            .downcast_ref::<hyper::Error>()
            .is_some_and(|error| error.is_incomplete_message())
        {
            return true;
        }
        if let Some(error) = error.downcast_ref::<io::Error>() {
            use io::ErrorKind::{
                BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected, UnexpectedEof,
            };
            // The last is what rustls says if the server ends TLS without a word.
            return matches!(
                error.kind(),
                BrokenPipe | ConnectionAborted | ConnectionReset | NotConnected | UnexpectedEof
            );
        }
        cause = error.source();
    }
    false
}

/// Sanderling: what talks to servers, in this process or in one of its own.
pub enum Network {
    Here(Clients),
    Apart(apart::Client),
}

impl Network {
    /// `certificate` returns the one of this site if it was refused.
    pub(crate) async fn request(
        &self,
        routes: &Routes,
        request: hyper::Request<BoxedBody>,
        is_secure: bool,
        certificate: impl FnOnce() -> Option<CertificateDer<'static>>,
    ) -> Result<hyper::Response<Decoder>, NetworkError> {
        let clients = match self {
            Self::Here(clients) => clients,
            Self::Apart(client) => {
                if let Some(companion) = companion(request.uri(), routes) {
                    client.prepare(routes, &companion, true);
                }
                return client.request(routes, request, is_secure, certificate).await;
            },
        };
        let meter = request.extensions().get::<Meter>().cloned();
        match send(&clients.client(routes), request).await {
            Ok(mut response) => {
                if let Some(meter) = meter {
                    response.extensions_mut().insert(meter);
                }
                Ok(Decoder::detect(response.map(|body| body.boxed()), is_secure))
            },
            Err(error) => {
                warn!("network error: {error:?}");
                Err(match proxy::failure_in(&error) {
                    Some(failure) => crate::http_loader::describe_proxy_failure(failure),
                    None => NetworkError::from_hyper_error(&error, certificate()),
                })
            },
        }
    }

    pub(crate) fn prepare(&self, routes: &Routes, address: Destination, unless_connected: bool) {
        match self {
            Self::Here(clients) => clients
                .connector(routes)
                .prepare_if(address, unless_connected),
            Self::Apart(client) => client.prepare(routes, &address, unless_connected),
        }
    }
}

pub fn create_http_client(tls_config: TlsConfig) -> Arc<Network> {
    Arc::new(Network::Here(Clients::new(tls_config)))
}

fn create_client(tls_config: &TlsConfig, routes: Routes, door: Option<Door>) -> (ServoClient, EarlyConnector) {
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls_config.clone())
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(ProxyConnector {
            client: ServoHttpConnector::new(),
            routes: routes.clone(),
            tls_config: tls_config.clone(),
            door: door.clone(),
        });
    let connector =
        EarlyConnector::new(InstrumentedConnector::from(connector), routes, door.is_some());
    (
        create_http_client_with_connector(connector.clone()),
        connector,
    )
}

fn create_http_client_with_connector(connector: EarlyConnector) -> ServoClient {
    Client::builder(TokioExecutor {})
        .http1_title_case_headers(true)
        // The default 16 KiB size is insufficient for certain sites like YouTube
        .http2_max_header_list_size(HTTP2_MAX_HEADER_LIST_SIZE)
        // This is necessary to allow hyper to perform various background tasks for HTTP/2.
        .timer(TokioTimer::new())
        // This is necessary for hyper to reap unused idle keep-alive connections.
        .pool_timer(TokioTimer::new())
        // Other browsers control the maximum connections per host, tyipcally set to 6, but hyper
        // does not allow controlling this directly. Until we have code to manually do that, this
        // limit controls the maximum idle connections per host, which we still don't want to grow
        // without bound.
        .pool_max_idle_per_host(6)
        .build(connector)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_secret_counts_once_and_for_one_host() {
        let manager = CertificateErrorOverrideManager::new();
        let (first, second) = (
            manager.refuse("a.test", vec![1]),
            manager.refuse("b.test", vec![1]),
        );
        assert!(first != second && !manager.allow_refused("") && !manager.allow_refused("a.test"));
        assert!(manager.allow_refused(&first) && !manager.allow_refused(&first));
        let allowed = manager.0.lock().overrides.clone();
        assert_eq!(allowed.len(), 1);
        assert_eq!(allowed[0].0, ServerName::try_from("a.test").unwrap());
        for _ in 0..MOST_REFUSED {
            manager.refuse("c.test", vec![1]);
        }
        assert!(!manager.allow_refused(&second));
    }

    /// Reads one request with its body.
    fn read_request(stream: &mut std::net::TcpStream) -> Option<String> {
        use std::io::Read;
        let mut text = String::new();
        loop {
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let head = head.to_lowercase();
                let length = head.split("content-length: ").nth(1);
                let length = length.and_then(|rest| rest.lines().next()?.parse().ok());
                if body.len() >= length.unwrap_or(0) {
                    return Some(text);
                }
            }
            let mut part = [0; 1024];
            let length = stream.read(&mut part).ok().filter(|length| *length != 0)?;
            text.push_str(std::str::from_utf8(&part[..length]).unwrap());
        }
    }

    #[test]
    fn requests_on_a_connection_that_was_just_closed_are_sent_again() {
        use std::io::Write;

        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        let (sender, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Answers the first request of each connection, and ends at the second. The fourth
            // connection ends at once.
            for (number, stream) in server.incoming().enumerate() {
                let sender = sender.clone();
                let mut stream = stream.unwrap();
                std::thread::spawn(move || {
                    let Some(request) = read_request(&mut stream) else {
                        return;
                    };
                    sender.send((number, request)).unwrap();
                    if number == 3 {
                        return;
                    }
                    let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{number}");
                    stream.write_all(answer.as_bytes()).unwrap();
                    if let Some(request) = read_request(&mut stream) {
                        sender.send((number, request)).unwrap();
                    }
                });
            }
        });

        let manager = CertificateErrorOverrideManager::new();
        let config = create_tls_config(CACertificates::Default, false, manager);
        let clients = Clients::new(config);
        let _runtime = crate::async_runtime::init_async_runtime();
        let ask = |method: &str, body: &'static str| {
            let body = Full::new(Bytes::from_static(body.as_bytes()));
            let request = hyper::Request::builder()
                .method(method)
                .uri(&address)
                .body(body.map_err(|error| match error {}).boxed())
                .unwrap();
            let client = clients.client(&proxy::direct());
            crate::async_runtime::spawn_blocking_task(async move {
                let response = send(&client, request).await.ok()?;
                let body = response.into_body().collect().await.unwrap().to_bytes();
                // The connection is free again only then.
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some(String::from_utf8(body.to_vec()).unwrap())
            })
        };
        let numbers = || requests.try_iter().map(|(number, _)| number).collect::<Vec<_>>();

        assert_eq!(ask("GET", "").as_deref(), Some("0"));
        assert_eq!(numbers(), [0]);
        assert_eq!(ask("GET", "").as_deref(), Some("1"));
        assert_eq!(numbers(), [0, 1]);
        assert_eq!(ask("POST", "a message").as_deref(), Some("2"));
        let posts = requests.try_iter().collect::<Vec<_>>();
        assert_eq!(posts.iter().map(|(number, _)| *number).collect::<Vec<_>>(), [1, 2]);
        assert!(posts.iter().all(|(_, request)| request.ends_with("\r\n\r\na message")));
        // A body that stops early never reaches the server as a whole request.
        let request = hyper::Request::builder().method("POST").uri(&address);
        let request = request.body(BoxedBody::new(Stopped(9))).unwrap();
        let client = clients.client(&proxy::direct());
        assert!(
            crate::async_runtime::spawn_blocking_task(async move { send(&client, request).await })
                .is_err()
        );
        assert_eq!(numbers(), [0; 0]);
        // A new connection that ends without an answer is an error.
        assert_eq!(ask("POST", ""), None);
        assert_eq!(numbers(), [3]);
    }
}
