/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashSet;
use std::iter::FromIterator;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use async_recursion::async_recursion;
use content_security_policy::percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
#[cfg(feature = "devtools")]
use devtools_traits::HttpResponseBody as DevtoolsHttpResponseBody;
use embedder_traits::{AuthenticationResponse, GenericEmbedderProxy};
use futures::{TryFutureExt, TryStreamExt, future};
use headers::authorization::Basic;
use headers::{
    AccessControlAllowCredentials, AccessControlAllowHeaders, AccessControlAllowMethods,
    AccessControlMaxAge, AccessControlRequestMethod, Authorization, CacheControl, ContentLength,
    HeaderMapExt, IfModifiedSince, LastModified, Pragma, Referer, StrictTransportSecurity,
    UserAgent,
};
use http::header::{
    self, ACCEPT, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_REQUEST_HEADERS,
    ACCESS_CONTROL_REQUEST_METHOD, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LANGUAGE,
    CONTENT_LOCATION, CONTENT_TYPE, HeaderValue, RANGE, WWW_AUTHENTICATE,
};
use http::{HeaderMap, Method, Request as HyperRequest, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::Response as HyperResponse;
use hyper::body::{Bytes, Frame};
use hyper::ext::ReasonPhrase;
use hyper::header::{HeaderName, TRANSFER_ENCODING};
use ipc_channel::IpcError;
use ipc_channel::ipc::{self, IpcSender};
use ipc_channel::router::ROUTER;
use log::{debug, error, info, log_enabled, warn};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::fetch::headers::get_value_from_header_list;
use net_traits::http_status::HttpStatus;
use net_traits::page_policies;
use net_traits::page_redirects::{self, PageRedirect};
use net_traits::policy_container::{EmbedderPolicyValue, RequestPolicyContainer};
use net_traits::cookie_context::{CookieContext, PassedOn};
use net_traits::pub_domains::{is_same_site, reg_suffix};
use net_traits::request::{
    BodyChunkRequest, BodyChunkResponse, CacheMode, CredentialsMode, Destination, Initiator,
    Origin, RedirectMode, Referrer, Request, RequestBuilder, RequestMode,
    ResponseTainting, ServiceWorkersMode, TraversableForUserPrompts, get_cors_unsafe_header_names,
    is_cors_non_wildcard_request_header_name, is_cors_safelisted_method,
};
use net_traits::response::{CacheState, RedirectTaint, Response, ResponseBody, ResponseType};
use net_traits::{
    CookieSource, DOCUMENT_ACCEPT_HEADER_VALUE, DiscardFetch, NetworkError, RedirectEndValue,
    RedirectStartValue, ReferrerPolicy, ResourceAttribute, ResourceFetchTiming,
    ResourceFetchTimingContainer, ResourceTimeValue, ResourceTimingType, ServoCipherSuite,
    ServoNamedGroup, ServoProtocolVersion, TlsSecurityInfo, TlsSecurityState,
};
use parking_lot::{Mutex, RwLock};
use profile_traits::mem::{Report, ReportKind};
use profile_traits::path;
#[cfg(feature = "tracing")]
use profile_traits::trace_span;
use rustc_hash::FxHashMap;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::GenericSharedMemory;
use servo_base::id::HistoryStateId;
use servo_config::pref;
use servo_url::origin::{BROWSER_SCHEME, EXTENSION_SCHEME};
use servo_url::outside::leads_outside;
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::mpsc::{
    Receiver as TokioReceiver, Sender as TokioSender, UnboundedReceiver, UnboundedSender, channel,
    unbounded_channel,
};
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
#[cfg(feature = "tracing")]
use tracing::Instrument;
use uuid::Uuid;

use crate::async_runtime::spawn_task;
use crate::connector::{
    CertificateErrorOverrideManager, Network, TlsHandshakeInfo, create_tls_config,
};
use crate::cookie::ServoCookie;
use crate::cookie_storage::CookieStorage;
use crate::decoder::Decoder;
#[cfg(feature = "devtools")]
use crate::devtools::{
    body_for_devtools, prepare_devtools_request, send_request_to_devtools,
    send_response_values_to_devtools,
};
use crate::devtools::{
    send_early_httprequest_to_devtools, send_response_to_devtools, send_security_info_to_devtools,
};
use crate::embedder::NetToEmbedderMsg;
use crate::fetch::cors_cache::CorsCache;
use crate::fetch::fetch_params::FetchParams;
use crate::fetch::headers::{SecFetchDest, SecFetchMode, SecFetchSite, SecFetchUser};
use crate::fetch::methods::{Data, DoneChannel, FetchContext, Target, describe, fetch, main_fetch};
use crate::hsts::HstsList;
use crate::http_cache::{
    CacheKey, CachedResourcesOrGuard, HttpCache, ValidationStatus, construct_response,
    invalidate_cached_resources, is_early_page, refresh,
};
use crate::page_order::wait_for_more_important_files;
use crate::prepared;
use crate::service_workers;
use crate::proxy::{self, Routes, Server};
use crate::inspector::{self, Meter};
use crate::request_filter::{self, Action, Stage};
use crate::resource_thread::{AuthCache, AuthCacheEntry};
use crate::websocket_loader::start_websocket;

#[cfg(feature = "devtools")]
type DevtoolsResponse = Option<devtools_traits::ChromeToDevtoolsControlMsg>;

#[cfg(not(feature = "devtools"))]
type DevtoolsResponse = Option<()>;

/// The various states an entry of the HttpCache can be in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HttpCacheEntryState {
    /// The entry is fully up-to-date,
    /// there are no pending concurrent stores,
    /// and it is ready to construct cached responses.
    ReadyToConstruct,
    /// The entry is pending a number of concurrent stores.
    PendingStore(usize),
}

pub struct HttpState {
    pub hsts_list: RwLock<HstsList>,
    pub cookie_jar: RwLock<CookieStorage>,
    pub http_cache: HttpCache,
    pub auth_cache: RwLock<AuthCache>,
    pub cors_cache: RwLock<CorsCache>,
    pub history_states: RwLock<FxHashMap<HistoryStateId, Vec<u8>>>,
    /// Changed for Sanderling: one for each proxy.
    pub client: StdArc<Network>,
    pub override_manager: CertificateErrorOverrideManager,
    pub embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    /// Sanderling: whether this state belongs to private (incognito) windows. Used to clear only
    /// the matching storage for a `Clear-Site-Data: "storage"` response.
    pub is_private: bool,
}

impl HttpState {
    pub(crate) fn memory_reports(&self, suffix: &str, ops: &mut MallocSizeOfOps) -> Vec<Report> {
        vec![
            Report {
                path: path!["memory-cache", suffix],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.http_cache.size_of(ops),
            },
            Report {
                path: path!["hsts-list", suffix],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.hsts_list.read().size_of(ops),
            },
            Report {
                path: path!["auth cache", suffix],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.auth_cache.read().size_of(ops),
            },
            Report {
                path: path!["cookie storage", suffix],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.cookie_jar.read().size_of(ops),
            },
        ]
    }

    /// Changed for Sanderling: `proxy` is the one that asks, if it is not the site. Extensions are
    /// asked before the user.
    async fn request_authentication(
        &self,
        request: &Request,
        response: &Response,
        proxy: Option<&Server>,
    ) -> Option<AuthenticationResponse> {
        let url = request.current_url();
        let challenger = match proxy {
            Some(server) => (&*server.host, server.port),
            None => (
                url.host_str().unwrap_or_default(),
                url.port_or_known_default().unwrap_or_default(),
            ),
        };
        let reply = request_filter::tell(Stage::AuthRequired, request, |moment| {
            moment.headers = Some(&response.headers);
            moment.status = Some(&response.status);
            moment.challenger = Some(challenger);
            moment.is_proxy = proxy.is_some();
        })
        .await;
        if let Some((username, password)) = reply.credentials {
            return Some(AuthenticationResponse { username, password });
        }
        if matches!(reply.action, Action::Block) {
            return None;
        }

        // We do not make an authentication request for non-WebView associated HTTP requests.
        let webview_id = request.target_webview_id?;
        // If this is not actually a navigation request return None.
        if request.mode != RequestMode::Navigate {
            return None;
        }

        let asks = match proxy {
            Some(server) => ServoUrl::parse(&server.to_string()).ok()?,
            None => request.url(),
        };
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.embedder_proxy
            .send(NetToEmbedderMsg::RequestAuthentication(
                webview_id,
                asks,
                proxy.is_some(),
                sender,
            ));
        receiver.await.ok()?
    }
}

/// Step 11 of <https://fetch.spec.whatwg.org/#concept-fetch>.
pub(crate) fn set_default_accept(request: &mut Request) {
    // Step 11. If request’s header list does not contain `Accept`, then:
    if request.headers.contains_key(header::ACCEPT) {
        return;
    }

    // Step 11.2. If request’s initiator is "prefetch", then set value to the document `Accept` header value.
    let value = if request.initiator == Initiator::Prefetch {
        DOCUMENT_ACCEPT_HEADER_VALUE
    } else {
        // Step 11.3. Otherwise, the user agent should set value to the first matching statement,
        // if any, switching on request’s destination:
        match request.destination {
            Destination::Document | Destination::Frame | Destination::IFrame => {
                DOCUMENT_ACCEPT_HEADER_VALUE
            },
            Destination::Image => {
                // Changed for Sanderling: many servers send much smaller files if they are told that
                // WebP is understood.
                HeaderValue::from_static(
                    "image/webp,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5",
                )
            },
            Destination::Json => HeaderValue::from_static("application/json,*/*;q=0.5"),
            Destination::Style => HeaderValue::from_static("text/css,*/*;q=0.1"),
            Destination::Text => HeaderValue::from_static("text/plain,*/*;q=0.5"),
            // Step 11.1. Let value be `*/*`.
            _ => HeaderValue::from_static("*/*"),
        }
    };

    // Step 11.4. Append (`Accept`, value) to request’s header list.
    request.headers.insert(header::ACCEPT, value);
}

fn set_default_accept_encoding(headers: &mut HeaderMap) {
    if headers.contains_key(header::ACCEPT_ENCODING) {
        return;
    }

    // TODO(eijebong): Change this once typed headers are done
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, deflate, br, zstd"),
    );
}

/// Added for Sanderling: tells the server what to send first (<https://www.rfc-editor.org/rfc/rfc9218>).
/// It would otherwise share the connection evenly between the style sheets and all the images.
fn set_default_priority(request: &mut Request) {
    let priority = match request.destination {
        _ if request.initiator == Initiator::Prefetch => "u=6",
        Destination::Document | Destination::Frame | Destination::IFrame => "u=0, i",
        Destination::Style | Destination::Font => "u=0",
        Destination::Script => "u=1",
        Destination::None | Destination::Json => "u=1, i",
        Destination::Image | Destination::Audio | Destination::Video => "u=4, i",
        _ => return,
    };
    if !request.headers.contains_key("priority") {
        request
            .headers
            .insert("priority", HeaderValue::from_static(priority));
    }
}

/// <https://w3c.github.io/webappsec-referrer-policy/#referrer-policy-state-no-referrer-when-downgrade>
fn no_referrer_when_downgrade(referrer_url: ServoUrl, current_url: ServoUrl) -> Option<ServoUrl> {
    // Step 1
    if referrer_url.is_potentially_trustworthy() && !current_url.is_potentially_trustworthy() {
        return None;
    }
    // Step 2
    strip_url_for_use_as_referrer(referrer_url, false)
}

/// <https://w3c.github.io/webappsec-referrer-policy/#referrer-policy-strict-origin>
fn strict_origin(referrer_url: ServoUrl, current_url: ServoUrl) -> Option<ServoUrl> {
    // Step 1
    if referrer_url.is_potentially_trustworthy() && !current_url.is_potentially_trustworthy() {
        return None;
    }
    // Step 2
    strip_url_for_use_as_referrer(referrer_url, true)
}

/// <https://w3c.github.io/webappsec-referrer-policy/#referrer-policy-strict-origin-when-cross-origin>
fn strict_origin_when_cross_origin(
    referrer_url: ServoUrl,
    current_url: ServoUrl,
) -> Option<ServoUrl> {
    // Step 1
    if referrer_url.origin() == current_url.origin() {
        return strip_url_for_use_as_referrer(referrer_url, false);
    }
    // Step 2
    if referrer_url.is_potentially_trustworthy() && !current_url.is_potentially_trustworthy() {
        return None;
    }
    // Step 3
    strip_url_for_use_as_referrer(referrer_url, true)
}

/// <https://html.spec.whatwg.org/multipage/#schemelessly-same-site>
fn is_schemelessy_same_site(site_a: &ImmutableOrigin, site_b: &ImmutableOrigin) -> bool {
    // Step 1
    if !site_a.is_tuple() && !site_b.is_tuple() && site_a == site_b {
        true
    } else if site_a.is_tuple() && site_b.is_tuple() {
        // Step 2.1
        let host_a = site_a.host().map(|h| h.to_string()).unwrap_or_default();
        let host_b = site_b.host().map(|h| h.to_string()).unwrap_or_default();

        let host_a_reg = reg_suffix(&host_a);
        let host_b_reg = reg_suffix(&host_b);

        // Step 2.2-2.3
        (site_a.host() == site_b.host() && host_a_reg.is_empty()) ||
            (host_a_reg == host_b_reg && !host_a_reg.is_empty())
    } else {
        // Step 3
        false
    }
}

/// <https://w3c.github.io/webappsec-referrer-policy/#strip-url>
fn strip_url_for_use_as_referrer(mut url: ServoUrl, origin_only: bool) -> Option<ServoUrl> {
    const MAX_REFERRER_URL_LENGTH: usize = 4096;
    // Step 2
    if url.is_local_scheme() {
        return None;
    }
    // Step 3-6
    {
        let url = url.as_mut_url();
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_fragment(None);
        // Note: The result of serializing referrer url should not be
        // greater than 4096 as specified in Step 6 of
        // https://w3c.github.io/webappsec-referrer-policy/#determine-requests-referrer
        if origin_only || url.as_str().len() > MAX_REFERRER_URL_LENGTH {
            url.set_path("");
            url.set_query(None);
        }
    }
    // Step 7
    Some(url)
}

/// <https://w3c.github.io/webappsec-referrer-policy/#referrer-policy-same-origin>
fn same_origin(referrer_url: ServoUrl, current_url: ServoUrl) -> Option<ServoUrl> {
    // Step 1
    if referrer_url.origin() == current_url.origin() {
        return strip_url_for_use_as_referrer(referrer_url, false);
    }
    // Step 2
    None
}

/// <https://w3c.github.io/webappsec-referrer-policy/#referrer-policy-origin-when-cross-origin>
fn origin_when_cross_origin(referrer_url: ServoUrl, current_url: ServoUrl) -> Option<ServoUrl> {
    // Step 1
    if referrer_url.origin() == current_url.origin() {
        return strip_url_for_use_as_referrer(referrer_url, false);
    }
    // Step 2
    strip_url_for_use_as_referrer(referrer_url, true)
}

/// <https://w3c.github.io/webappsec-referrer-policy/#determine-requests-referrer>
pub fn determine_requests_referrer(
    referrer_policy: ReferrerPolicy,
    referrer_source: ServoUrl,
    current_url: ServoUrl,
) -> Option<ServoUrl> {
    match referrer_policy {
        ReferrerPolicy::EmptyString | ReferrerPolicy::NoReferrer => None,
        ReferrerPolicy::Origin => strip_url_for_use_as_referrer(referrer_source, true),
        ReferrerPolicy::UnsafeUrl => strip_url_for_use_as_referrer(referrer_source, false),
        ReferrerPolicy::StrictOrigin => strict_origin(referrer_source, current_url),
        ReferrerPolicy::StrictOriginWhenCrossOrigin => {
            strict_origin_when_cross_origin(referrer_source, current_url)
        },
        ReferrerPolicy::SameOrigin => same_origin(referrer_source, current_url),
        ReferrerPolicy::OriginWhenCrossOrigin => {
            origin_when_cross_origin(referrer_source, current_url)
        },
        ReferrerPolicy::NoReferrerWhenDowngrade => {
            no_referrer_when_downgrade(referrer_source, current_url)
        },
    }
}

fn set_request_cookies(
    url: &ServoUrl,
    headers: &mut HeaderMap,
    cookie_jar: &mut CookieStorage,
    context: &CookieContext,
) {
    cookie_jar.remove_expired_cookies_for_url(url);
    if let Some(cookie_list) = cookie_jar.cookies_for_url(url, CookieSource::HTTP, context) &&
        let Ok(cookie_list_header_value) = HeaderValue::from_bytes(cookie_list.as_bytes())
    {
        headers.insert(header::COOKIE, cookie_list_header_value);
    }
}

fn set_cookie_for_url(
    store: impl FnOnce(ServoCookie, &ServoUrl, CookieSource),
    request: &ServoUrl,
    cookie_val: &str,
    context: &CookieContext,
) {
    let source = CookieSource::HTTP;

    if let Some(cookie) = ServoCookie::from_cookie_string(cookie_val, request, source) &&
        let Some(cookie) = cookie.allowed_in(context)
    {
        store(cookie, request, source);
    }
}

fn set_cookies_from_headers(
    url: &ServoUrl,
    headers: &HeaderMap,
    mut store: impl FnMut(ServoCookie, &ServoUrl, CookieSource),
    context: &CookieContext,
) {
    for cookie in headers.get_all(header::SET_COOKIE) {
        let cookie_bytes = cookie.as_bytes();
        if !ServoCookie::is_valid_name_or_value(cookie_bytes) {
            continue;
        }
        if let Ok(cookie_str) = std::str::from_utf8(cookie_bytes) {
            set_cookie_for_url(&mut store, url, cookie_str, context);
        }
    }
}

/// Which Clear-Site-Data directives a response asked for.
/// <https://w3c.github.io/webappsec-clear-site-data/>
#[derive(Default)]
struct ClearSiteData {
    cookies: bool,
    cache: bool,
    storage: bool,
}

/// Parses the `Clear-Site-Data` response header. Its value is a list of quoted tokens, e.g.
/// `"cookies", "storage"`. The `executionContexts` directive is not honored.
fn parse_clear_site_data(headers: &HeaderMap) -> ClearSiteData {
    let mut result = ClearSiteData::default();
    for value in headers.get_all("clear-site-data") {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for directive in value.split(',') {
            match directive.trim().trim_matches('"') {
                "cookies" => result.cookies = true,
                "cache" => result.cache = true,
                "storage" => result.storage = true,
                "*" => {
                    result.cookies = true;
                    result.cache = true;
                    result.storage = true;
                },
                _ => {},
            }
        }
    }
    result
}

/// How long a response with `Clear-Site-Data: "storage"` waits until the storage is cleared.
const LONGEST_WAIT_FOR_CLEARING: Duration = Duration::from_secs(10);

/// Processes the `cookies` part of the `Clear-Site-Data` response header.
///
/// Only honored over a potentially trustworthy (secure) connection, so one site cannot clear
/// another's cookies over plain HTTP.
fn clear_site_data(url: &ServoUrl, headers: &HeaderMap, cookie_jar: &RwLock<CookieStorage>) {
    if !url.is_potentially_trustworthy() {
        return;
    }
    if parse_clear_site_data(headers).cookies {
        // clear_storage keys on the registrable domain, which matches the cookie store's own
        // scope, so this clears the origin's cookies across its subdomains and no further.
        cookie_jar.write().clear_storage(Some(url));
    }
}

fn build_tls_security_info(handshake: &TlsHandshakeInfo, hsts_enabled: bool) -> TlsSecurityInfo {
    // Simplified security state determination:
    // Servo uses rustls, which only supports TLS 1.2+ and secure cipher suites (GCM, ChaCha20-Poly1305).
    // rustls does NOT support TLS 1.0, TLS 1.1, SSL, or weak ciphers (RC4, 3DES, CBC, etc).
    // Therefore, any successful TLS connection is secure by design.
    //
    // We only check for missing handshake information as a defensive measure.

    let state = if handshake.protocol_version.is_none() || handshake.cipher_suite.is_none() {
        // Missing handshake information indicates an incomplete or failed connection
        TlsSecurityState::Insecure
    } else {
        // rustls guarantees TLS 1.2+ with secure ciphers
        TlsSecurityState::Secure
    };

    TlsSecurityInfo {
        state,
        weakness_reasons: Vec::new(), // rustls never negotiates weak crypto
        protocol_version: handshake.protocol_version.map(ServoProtocolVersion),
        cipher_suite: handshake.cipher_suite.map(ServoCipherSuite),
        kea_group_name: handshake.kea_group_name.map(ServoNamedGroup),
        signature_scheme_name: handshake.signature_scheme_name.clone(),
        alpn_protocol: handshake.alpn_protocol.clone(),
        certificate_chain_der: handshake.certificate_chain_der.clone(),
        certificate_transparency: None,
        hsts: hsts_enabled,
        hpkp: false,
        used_ech: handshake.used_ech,
        used_delegated_credentials: false,
        used_ocsp: false,
        used_private_dns: false,
    }
}

fn auth_from_cache(
    auth_cache: &RwLock<AuthCache>,
    origin: &ImmutableOrigin,
) -> Option<Authorization<Basic>> {
    if let Some(auth_entry) = auth_cache
        .read()
        .entries
        .get(origin.ascii_serialization().as_ref())
    {
        let user_name = &auth_entry.user_name;
        let password = &auth_entry.password;
        Some(Authorization::basic(user_name, password))
    } else {
        None
    }
}

/// Messages from the IPC route to the fetch worker,
/// used to fill the body with bytes coming-in over IPC.
enum BodyChunk {
    /// A chunk of bytes.
    Chunk(GenericSharedMemory),
    /// Body is done.
    Done,
}

/// The stream side of the body passed to hyper.
enum BodyStream {
    /// A receiver that can be used in Body::wrap_stream,
    /// for streaming the request over the network.
    Chunked(TokioReceiver<Result<Frame<Bytes>, hyper::Error>>),
    /// A body whose bytes are buffered
    /// and sent in one chunk over the network.
    Buffered(UnboundedReceiver<BodyChunk>),
}

/// The sink side of the body passed to hyper,
/// used to enqueue chunks.
enum BodySink {
    /// A Tokio sender used to feed chunks to the network stream.
    Chunked(TokioSender<Result<Frame<Bytes>, hyper::Error>>),
    /// A Crossbeam sender used to send chunks to the fetch worker,
    /// where they will be buffered
    /// in order to ensure they are not streamed them over the network.
    Buffered(UnboundedSender<BodyChunk>),
}

impl BodySink {
    fn transmit_bytes(&self, bytes: GenericSharedMemory) {
        match self {
            BodySink::Chunked(sender) => {
                let sender = sender.clone();
                spawn_task(async move {
                    let _ = sender
                        .send(Ok(Frame::data(Bytes::copy_from_slice(&bytes))))
                        .await;
                });
            },
            BodySink::Buffered(sender) => {
                let _ = sender.send(BodyChunk::Chunk(bytes));
            },
        }
    }

    fn close(self) {
        match self {
            BodySink::Chunked(_) => {},
            BodySink::Buffered(sender) => {
                let _ = sender.send(BodyChunk::Done);
            },
        }
    }
}

fn request_body_stream_closed_error(action: &str) -> NetworkError {
    NetworkError::Crash(format!(
        "Request body stream has already been closed while trying to {action}."
    ))
}

fn log_request_body_stream_closed(action: &str, error: Option<&IpcError>) {
    match error {
        Some(error) => {
            error!("Request body stream has already been closed while trying to {action}: {error}")
        },
        None => error!("Request body stream has already been closed while trying to {action}."),
    }
}

fn log_fetch_terminated_send_failure(terminated_with_error: bool, context: &str) {
    warn!(
        "Failed to notify request-body stream termination state ({terminated_with_error}) while {context} because the receiver was already dropped."
    );
}

const FRAGMENT: &AsciiSet = &CONTROLS.add(b'|').add(b'{').add(b'}');

#[servo_tracing::instrument(skip_all, fields(url=url.as_str()))]
/// This sets up the callback infrastructure to send body frames to `body_sender` and fires the client request.
async fn obtain_response(
    fetch_params: &mut FetchParams,
    // Changed for Sanderling: with what a proxy wants to know.
    (client, routes, proxy_authorization): (&Network, &Routes, Option<HeaderValue>),
    url: &ServoUrl,
    body_sender: Option<StdArc<Mutex<Option<IpcSender<BodyChunkRequest>>>>>,
    request_id: Option<&Uuid>,
    context: &FetchContext,
    fetch_terminated: UnboundedSender<bool>,
) -> Result<(HyperResponse<Decoder>, DevtoolsResponse), NetworkError> {
    let post = inspector::post(&fetch_params.request);
    // Pages can ask for the size too.
    let meter = Some(inspector::meter(fetch_params.request.id).unwrap_or_default());
    #[cfg(feature = "devtools")]
    let (destination, pipeline_id, browsing_context_id) = {
        let request = &fetch_params.request;

        (
            request.destination,
            request.pipeline_id,
            request.target_webview_id.map(Into::into),
        )
    };

    let method = &fetch_params.request.method;
    let source_is_null = fetch_params
        .request
        .body
        .as_ref()
        .is_some_and(|body| body.source_is_null());
    let headers = &mut fetch_params.request.headers;

    #[cfg(feature = "devtools")]
    let devtools_bytes = StdArc::new(Mutex::new(vec![]));

    // https://url.spec.whatwg.org/#percent-encoded-bytes
    let encoded_url = utf8_percent_encode(url.as_str(), FRAGMENT).to_string();

    let request = if let Some(chunk_requester) = body_sender {
        let (sink, stream) = if source_is_null {
            // Step 4.2 of https://fetch.spec.whatwg.org/#concept-http-network-fetch
            // TODO: this should not be set for HTTP/2(currently not supported?).
            headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));

            let (sender, receiver) = channel(1);
            (BodySink::Chunked(sender), BodyStream::Chunked(receiver))
        } else {
            // Note: Hyper seems to already buffer bytes when the request appears not stream-able,
            // see https://github.com/hyperium/hyper/issues/2232#issuecomment-644322104
            //
            // However since this doesn't appear documented, and we're using an ancient version,
            // for now we buffer manually to ensure we don't stream requests
            // to servers that might not know how to handle them.
            let (sender, receiver) = unbounded_channel();
            (BodySink::Buffered(sender), BodyStream::Buffered(receiver))
        };

        #[cfg(feature = "devtools")]
        obtain_response_setup_router_callback(
            Some(devtools_bytes.clone()),
            post,
            chunk_requester,
            sink,
            fetch_terminated,
        )?;

        #[cfg(not(feature = "devtools"))]
        obtain_response_setup_router_callback(None, post, chunk_requester, sink, fetch_terminated)?;

        let body = match stream {
            BodyStream::Chunked(receiver) => {
                let stream = ReceiverStream::new(receiver);
                BoxBody::new(http_body_util::StreamBody::new(stream))
            },
            BodyStream::Buffered(mut receiver) => {
                // Accumulate bytes received over IPC into a vector.
                let mut body = vec![];
                loop {
                    match receiver.recv().await {
                        Some(BodyChunk::Chunk(bytes)) => {
                            body.extend_from_slice(&bytes);
                        },
                        Some(BodyChunk::Done) => break,
                        None => warn!("Failed to read all chunks from request body."),
                    }
                }
                Full::new(body.into()).map_err(|_| unreachable!()).boxed()
            },
        };
        HyperRequest::builder()
            .method(method)
            .uri(encoded_url)
            .body(body)
    } else {
        HyperRequest::builder()
            .method(method)
            .uri(encoded_url)
            .body(
                http_body_util::Empty::new()
                    .map_err(|_| unreachable!())
                    .boxed(),
            )
    };

    // TODO(#21261) connect_start: set if a persistent connection is *not* used and the last non-redirected
    // fetch passes the timing allow check
    let connect_start = CrossProcessInstant::now();
    fetch_params.timing_info.set_attributes(&[
        ResourceAttribute::DomainLookupStart,
        ResourceAttribute::ConnectStart(connect_start),
    ]);

    // TODO: We currently don't know when the handhhake before the connection is done
    // so our best bet would be to set `secure_connection_start` here when we are currently
    // fetching on a HTTPS url.
    if url.scheme() == "https" {
        fetch_params
            .timing_info
            .set_attribute(ResourceAttribute::SecureConnectionStart);
    }

    let mut request = match request {
        Ok(request) => request,
        Err(error) => return Err(NetworkError::HttpError(error.to_string())),
    };
    *request.headers_mut() = headers.clone();
    // Not for sites, nor for the page's scripts to choose.
    request.headers_mut().remove(header::PROXY_AUTHORIZATION);
    if let Some(value) = proxy_authorization {
        request.headers_mut().insert(header::PROXY_AUTHORIZATION, value);
    }
    if let Some(meter) = meter {
        request.extensions_mut().insert(meter);
    }

    let connect_end = CrossProcessInstant::now();
    fetch_params
        .timing_info
        .set_attribute(ResourceAttribute::ConnectEnd(connect_end));

    let host = request.uri().host().unwrap_or("").to_owned();
    let override_manager = context.state.override_manager.clone();
    #[cfg(feature = "devtools")]
    let (request_id, pipeline_id, closure_url, method, send_start, headers) = (
        request_id.map(|value| value.to_owned()),
        pipeline_id,
        url.clone(),
        method.clone(),
        CrossProcessInstant::now(),
        headers.clone(),
    );
    let is_secure_scheme = url.is_secure_scheme();

    // Generally, we use a persistent connection, so we will also set other PerformanceResourceTiming
    //   attributes to this as well (domain_lookup_start, domain_lookup_end, connect_start, connect_end,
    //   secure_connection_start)
    fetch_params
        .timing_info
        .set_attribute(ResourceAttribute::RequestStart);

    let client_future = client
        .request(routes, request, is_secure_scheme, move || {
            override_manager.remove_certificate_failing_verification(host.as_str())
        })
        .map_ok(move |res| {
            // TODO(#21271) response_start: immediately after receiving first byte of response
            #[cfg(feature = "devtools")]
            let msg = if let Some(request_id) = request_id {
                let send_end = CrossProcessInstant::now();
                if let Some(pipeline_id) = pipeline_id {
                    if let Some(browsing_context_id) = browsing_context_id {
                        // XHR uses the default destination;
                        // other kinds of fetches (which haven't been implemented yet) do not.
                        // Once we support other kinds of fetches we'll need to be more fine grained here
                        // since things like image fetches are classified differently by devtools
                        let is_xhr = destination == Destination::None;

                        Some(prepare_devtools_request(
                            request_id,
                            closure_url,
                            method.clone(),
                            headers,
                            Some(devtools_bytes.lock().clone()),
                            pipeline_id,
                            (connect_end - connect_start).unsigned_abs(),
                            (send_end - send_start).unsigned_abs(),
                            destination,
                            is_xhr,
                            browsing_context_id,
                        ))
                    } else {
                        debug!("Not notifying devtools (no browsing_context_id)");
                        None
                    }
                    // TODO: ^This is not right, connect_start is taken before contructing the
                    // request and connect_end at the end of it. send_start is takend before the
                    // connection too. I'm not sure it's currently possible to get the time at the
                    // point between the connection and the start of a request.
                } else {
                    debug!("Not notifying devtools (no pipeline_id)");
                    None
                }
            } else {
                debug!("Not notifying devtools (no request_id)");
                None
            };

            (
                res,
                #[cfg(feature = "devtools")]
                msg,
                #[cfg(not(feature = "devtools"))]
                None,
            )
        });

    #[cfg(feature = "tracing")]
    {
        client_future.instrument(trace_span!("HyperRequest")).await
    }

    #[cfg(not(feature = "tracing"))]
    {
        client_future.await
    }
}

/// The words of a proxy that wants a name and a password come back as an error with them in it.
pub(crate) fn describe_proxy_failure(failure: &proxy::Failure) -> NetworkError {
    match failure.reason {
        proxy::Reason::NeedsSignIn(ref words) => {
            NetworkError::ResourceLoadError(format!("{PROXY_CHALLENGE}{}\n{words}", failure.server))
        },
        _ => NetworkError::HttpError(failure.to_string()),
    }
}

/// Setup the callback mechanism to forward chunks from the request received to the `chunk_requester`.
fn obtain_response_setup_router_callback(
    devtools_bytes: Option<StdArc<Mutex<Vec<u8>>>>,
    post: Option<inspector::Post>,
    chunk_requester: StdArc<Mutex<Option<IpcSender<BodyChunkRequest>>>>,
    sink: BodySink,
    fetch_terminated: UnboundedSender<bool>,
) -> Result<(), NetworkError> {
    let (body_chan, body_port) = ipc::channel().unwrap();

    {
        let mut lock = chunk_requester.lock();
        if let Some(chunk_requester) = lock.as_mut() {
            if let Err(error) = chunk_requester.send(BodyChunkRequest::Connect(body_chan)) {
                log_request_body_stream_closed("connect to the request body stream", Some(&error));
                return Err(request_body_stream_closed_error(
                    "connect to the request body stream",
                ));
            }

            // https://fetch.spec.whatwg.org/#concept-request-transmit-body
            // Request the first chunk, corresponding to Step 3 and 4.
            if let Err(error) = chunk_requester.send(BodyChunkRequest::Chunk) {
                log_request_body_stream_closed(
                    "request the first request body chunk",
                    Some(&error),
                );
                return Err(request_body_stream_closed_error(
                    "request the first request body chunk",
                ));
            }
        } else {
            log_request_body_stream_closed("connect to the request body stream", None);
            return Err(request_body_stream_closed_error(
                "connect to the request body stream",
            ));
        }
    }

    let mut sink = Some(sink);

    ROUTER.add_typed_route(
        body_port,
        Box::new(move |message| {
            info!("Received message");
            // Sanderling: a page's process can send anything, which must not end the browser.
            let message = message.unwrap_or_else(|error| {
                warn!("Could not read a part of a request: {error}");
                BodyChunkResponse::Error
            });
            let bytes = match message {
                BodyChunkResponse::Chunk(bytes) => bytes,
                BodyChunkResponse::Done => {
                    // Step 2.2.2. If fetchParams’s process request end-of-body is non-null,
                    // then run fetchParams’s process request end-of-body.
                    if fetch_terminated.send(false).is_err() {
                        log_fetch_terminated_send_failure(
                            false,
                            "handling request body completion",
                        );
                    }
                    if let Some(sink) = sink.take() {
                        sink.close();
                    }

                    return;
                },
                BodyChunkResponse::Error => {
                    // Step 4 and/or 5.
                    // TODO: differentiate between the two steps,
                    // where step 5 requires setting an `aborted` flag on the fetch.
                    if fetch_terminated.send(true).is_err() {
                        log_fetch_terminated_send_failure(
                            true,
                            "handling request body stream error",
                        );
                    }
                    if let Some(sink) = sink.take() {
                        sink.close();
                    }

                    return;
                },
            };

            #[cfg(feature = "devtools")]
            if let Some(devtools_bytes) = &devtools_bytes {
                devtools_bytes.lock().extend_from_slice(&bytes);
            }

            if let Some(post) = &post {
                post.add(&bytes);
            }

            // Step 5.1.2.2, transmit chunk over the network,
            // currently implemented by sending the bytes to the fetch worker.
            {
                let Some(sink) = sink.as_ref() else {
                    return;
                };
                sink.transmit_bytes(bytes);
            }

            // Step 5.1.2.3
            // Request the next chunk.
            let mut chunk_requester = chunk_requester.lock();
            if let Some(chunk_requester) = chunk_requester.as_mut() {
                if let Err(error) = chunk_requester.send(BodyChunkRequest::Chunk) {
                    log_request_body_stream_closed(
                        "request the next request body chunk",
                        Some(&error),
                    );
                    if fetch_terminated.send(true).is_err() {
                        log_fetch_terminated_send_failure(
                            true,
                            "handling failure to request the next request body chunk",
                        );
                    }
                    if let Some(sink) = sink.take() {
                        sink.close();
                    }
                }
            } else {
                log_request_body_stream_closed("request the next request body chunk", None);
                if fetch_terminated.send(true).is_err() {
                    log_fetch_terminated_send_failure(
                        true,
                        "handling a closed request body stream while requesting the next chunk",
                    );
                }
                if let Some(sink) = sink.take() {
                    sink.close();
                }
            }
        }),
    );

    Ok(())
}

/// [HTTP fetch](https://fetch.spec.whatwg.org/#concept-http-fetch)
#[async_recursion]
pub(crate) async fn http_fetch(
    fetch_params: &mut FetchParams,
    cors_flag: bool,
    cors_preflight_flag: bool,
    authentication_fetch_flag: bool,
    target: Target<'async_recursion>,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    // This is a new async fetch, reset the channel we are waiting on
    *done_chan = None;
    // Step 1. Let request be fetchParams’s request.

    // Step 2. Let response and internalResponse be null.
    let mut response: Option<Response> = None;

    // Step 3. If request’s service-workers mode is "all", then ask the worker that controls the
    // page. Also for the scripts of workers themselves, which are stored.
    if let Some(answer) = service_workers::handle(fetch_params, done_chan, context).await {
        if answer.is_network_error() {
            return answer;
        }
        response = Some(answer);
    }
    let request = &mut fetch_params.request;

    // Step 4. If response is null, then:
    if response.is_none() {
        // Step 4.1. If makeCORSPreflight is true and one of these conditions is true:
        if cors_preflight_flag {
            let (method_mismatch, header_mismatch) = {
                let mut cors_cache = context.state.cors_cache.write();
                let method_cache_match = cors_cache.match_method(request, &request.method);

                // > There is no method cache entry match for request's method using request, and either
                // > request's method is not a CORS-safelisted method or request's use-CORS-preflight flag
                // > is set.
                let method_mismatch = !method_cache_match &&
                    (!is_cors_safelisted_method(&request.method) || request.use_cors_preflight);

                // > There is at least one item in the CORS-unsafe request-header names with request's
                // > header list for which there is no header-name cache entry match using request.
                let header_mismatch = get_cors_unsafe_header_names(&request.headers)
                    .iter()
                    .any(|name| !cors_cache.match_header(request, name));
                (method_mismatch, header_mismatch)
            };

            // Then:
            if method_mismatch || header_mismatch {
                // Step 4.1.1. Let preflightResponse be the result of running
                // CORS-preflight fetch given request.
                let preflight_response = cors_preflight_fetch(request, context).await;
                // Step 4.1.2. If preflightResponse is a network error, then return preflightResponse.
                if let Some(error) = preflight_response.get_network_error() {
                    return Response::network_error(error.clone());
                }
            }
        }

        // Step 4.2. If request’s redirect mode is "follow",
        // then set request’s service-workers mode to "none".
        if request.redirect_mode == RedirectMode::Follow {
            request.service_workers_mode = ServiceWorkersMode::None;
        }

        // Step 4.3. Set response and internalResponse to the result of
        // running HTTP-network-or-cache fetch given fetchParams.
        let mut fetch_result = http_network_or_cache_fetch(
            fetch_params,
            authentication_fetch_flag,
            cors_flag,
            done_chan,
            context,
        )
        .await;
        if matches!(fetch_result.cache_state, CacheState::Local) {
            // Sanderling: nobody had to be asked.
            fetch_params
                .timing_info
                .set_attributes(&[ResourceAttribute::RequestStart, ResourceAttribute::ResponseStart]);
        }

        // Step 4.4. If request’s response tainting is "cors" and a CORS check for request
        // and response returns failure, then return a network error.
        if cors_flag && cors_check(&fetch_params.request, &fetch_result).is_err() {
            return Response::network_error(NetworkError::CorsGeneral);
        }

        // Step 4.5. If the TAO check for request and response returns failure,
        // then set request’s timing allow failed flag.
        if let Err(()) = tao_check(&fetch_params.request, &fetch_result) {
            fetch_params.timing_info.inner().mark_timing_check_failed();
        }
        fetch_result.return_internal = false;
        service_workers::look_at_page(&fetch_params.request, &fetch_result);
        response = Some(fetch_result);
    }

    let request = &mut fetch_params.request;

    // response is guaranteed to be something by now
    let mut response = response.unwrap();

    // Step 5: If either request’s response tainting or response’s type is "opaque",
    // and the cross-origin resource policy check with request’s origin, request’s client,
    // request’s destination, and internalResponse returns blocked, then return a network error.
    if (request.response_tainting == ResponseTainting::Opaque ||
        response.response_type == ResponseType::Opaque) &&
        request.client.as_ref().is_some_and(|client| {
            cross_origin_resource_policy_check(
                &request.origin,
                client.policy_container.embedder_policy.value,
                // Sanderling: one from a service worker hides its headers and address.
                response.actual_response(),
                ForNavigation::No,
            ) == CrossOriginResourcePolicy::Blocked
        })
    {
        return Response::network_error(NetworkError::CrossOriginResponse);
    }

    // Step 6. If internalResponse’s status is a redirect status:
    if response
        .actual_response()
        .status
        .try_code()
        .is_some_and(is_redirect_status)
    {
        // TODO Step 6.1. If request is a navigation request, then append to a request’s navigation
        // timing allow values list given request and internalResponse.

        // Step 6.2. If internalResponse’s status is not 303, request’s body is non-null,
        // and the connection uses HTTP/2, then user agents may, and are even encouraged to,
        // transmit an RST_STREAM frame.
        if response.actual_response().status != StatusCode::SEE_OTHER {
            // TODO: send RST_STREAM frame
        }

        // Step 6.3. Switch on request’s redirect mode:
        response = match request.redirect_mode {
            // Step 6.3."error".1. Set response to a network error.
            RedirectMode::Error => Response::network_error(NetworkError::RedirectError),
            RedirectMode::Manual => {
                // Step 6.3."manual".1. If request’s mode is "navigate", then set fetchParams’s controller’s
                // next manual redirect steps to run HTTP-redirect fetch given fetchParams and response.
                if request.mode == RequestMode::Navigate {
                    // TODO: We don't implement Fetch controller. Instead, we update the location url
                    // of the response here and don't call `http_redirect_fetch`. That's get called later.
                    // Once we have a fetch controller here, we should update the code as specced.
                    let location_url =
                        location_url_for_response(&response, request.current_url().fragment());
                    // Sanderling: a server cannot redirect to a page of an extension. Only the
                    // extension itself can.
                    let is_from_extension = response
                        .actual_response()
                        .headers
                        .contains_key(EXTENSION_REDIRECT);
                    let location_url = location_url.filter(|to| {
                        is_from_extension ||
                            !matches!(to, Ok(to) if to.scheme() == EXTENSION_SCHEME)
                    });
                    // Nor to one of the browser itself, which nobody can.
                    let location_url = location_url
                        .filter(|to| !matches!(to, Ok(to) if to.scheme() == BROWSER_SCHEME));
                    // Sanderling: this page belongs in another process.
                    if let Some(Ok(to)) = &location_url &&
                        page_redirects::changes_process(&request.current_url(), to) &&
                        let Err(error) = note_page_redirect(request, &response, to)
                    {
                        return Response::network_error(error);
                    }
                    // Those of other apps are for `outside_links`, and an error page says so of the
                    // rest.
                    if let Some(Ok(to)) = &location_url &&
                        !is_from_extension &&
                        !matches!(to.scheme(), "http" | "https") &&
                        !leads_outside(to.as_url())
                    {
                        return Response::network_error(NetworkError::UnsupportedScheme);
                    }
                    response.actual_response_mut().location_url = location_url;
                    response
                } else {
                    // Step 6.3."manual".2. Otherwise, set response to an opaque-redirect filtered
                    // response whose internal response is internalResponse.
                    response.to_filtered(ResponseType::OpaqueRedirect)
                }
            },
            RedirectMode::Follow => {
                // TODO Step 6.3."follow".1. Run the WebDriver BiDi response completed steps with
                // request and response.
                // set back to default
                response.return_internal = true;

                // Step 6.3."follow".2. Set response to the result of running HTTP-redirect fetch
                // given fetchParams and response.
                http_redirect_fetch(
                    fetch_params,
                    response,
                    cors_flag,
                    target,
                    done_chan,
                    context,
                )
                .await
            },
        };
    }

    // set back to default
    response.return_internal = true;
    fetch_params
        .timing_info
        .set_attribute(ResourceAttribute::RedirectCount(
            fetch_params.request.redirect_count as u16,
        ));

    response.resource_timing = fetch_params.timing_info.clone();

    // Step 7. Return response
    response
}

/// <https://fetch.spec.whatwg.org/#concept-tao-check>
fn tao_check(request: &Request, response: &Response) -> Result<(), ()> {
    // Step 1. Assert: request’s origin is not "client".
    let Origin::Origin(ref request_origin) = request.origin else {
        unreachable!("origin cannot be \"client\" at this point");
    };

    // Step 2. If request’s timing allow failed flag is set, then return failure.

    // Step 3. Let values be the result of getting, decoding, and splitting `Timing-Allow-Origin`
    // from response’s header list.
    let values: Vec<&str> = response
        .headers
        .get_all("Timing-Allow-Origin")
        .iter()
        .map(|header_value| header_value.to_str().unwrap_or(""))
        .collect();

    // Step 4. If values contains "*", then return success.
    if values.contains(&"*") {
        return Ok(());
    }

    // Step 5. If values contains the result of serializing a request origin with request, then
    // return success.
    if values
        .iter()
        .any(|header_str| *header_str == request_origin.ascii_serialization().as_ref())
    {
        return Ok(());
    }

    // Step 6. If request’s mode is "navigate" and request’s current URL’s origin is not same origin
    // with request’s origin, then return failure.
    if request.mode == RequestMode::Navigate && request.current_url().origin() != *request_origin {
        return Err(());
    }

    // Step 7. If request’s response tainting is "basic", then return success.
    if request.response_tainting == ResponseTainting::Basic {
        return Ok(());
    }

    // Step 8. Return failure.
    Err(())
}

// Convenience struct that implements Drop, for setting redirectEnd on function return
struct RedirectEndTimer(Option<ResourceFetchTimingContainer>);

impl RedirectEndTimer {
    fn neuter(&mut self) {
        self.0 = None;
    }
}

impl Drop for RedirectEndTimer {
    fn drop(&mut self) {
        let RedirectEndTimer(resource_fetch_timing_opt) = self;

        resource_fetch_timing_opt.as_ref().map_or((), |t| {
            t.set_attribute(ResourceAttribute::RedirectEnd(RedirectEndValue::Zero));
        })
    }
}

/// <https://fetch.spec.whatwg.org/#request-body-header-name>
static REQUEST_BODY_HEADER_NAMES: &[HeaderName] = &[
    CONTENT_ENCODING,
    CONTENT_LANGUAGE,
    CONTENT_LOCATION,
    CONTENT_TYPE,
];

/// <https://fetch.spec.whatwg.org/#concept-response-location-url>
fn location_url_for_response(
    response: &Response,
    request_fragment: Option<&str>,
) -> Option<Result<ServoUrl, String>> {
    // Step 1. If response’s status is not a redirect status, then return null.
    assert!(
        response
            .actual_response()
            .status
            .try_code()
            .is_some_and(is_redirect_status)
    );
    // Step 2. Let location be the result of extracting header list values given `Location` and response’s header list.
    let mut location = response
        .actual_response()
        .headers
        .get(header::LOCATION)
        .and_then(|header_value| {
            HeaderValue::to_str(header_value)
                .map(|location_string| {
                    // Step 3. If location is a header value, then set location to the result of parsing location with response’s URL.
                    ServoUrl::parse_with_base(response.actual_response().url(), location_string)
                        .map_err(|error| error.to_string())
                })
                .ok()
        });

    // Step 4. If location is a URL whose fragment is null, then set location’s fragment to requestFragment.
    if let Some(Ok(ref mut location)) = location &&
        location.fragment().is_none()
    {
        location.set_fragment(request_fragment);
    }
    // Step 5. Return location.
    location
}

/// Sanderling: marks a response that an extension redirects to an address that is not on the web.
const EXTENSION_REDIRECT: &str = "x-sanderling-extension-redirect";

/// Sanderling: on an answer that is not from the site but from a proxy which wants a name and a
/// password, and says which.
const PROXY_CHALLENGE: &str = "x-sanderling-proxy-challenge";

/// How often one request asks for them.
const MOST_PROXY_SIGN_INS: usize = 6;

fn challenger(response: &Response) -> Option<Server> {
    let value = response.headers.get(PROXY_CHALLENGE)?;
    Server::parse(value.to_str().ok()?, proxy::Kind::Http)
}

/// The place of the site's answer when a proxy wants a name and a password first.
/// `words` are from its `Proxy-Authenticate`, or empty.
fn proxy_challenge(
    url: &ServoUrl,
    server: &Server,
    words: &str,
    fetch_params: &FetchParams,
) -> Response {
    let mut response = Response::new(url.clone(), fetch_params.timing_info.inner().clone());
    let reason = b"Proxy Authentication Required".to_vec();
    response.status = HttpStatus::new(StatusCode::PROXY_AUTHENTICATION_REQUIRED, reason);
    if let Ok(value) = HeaderValue::from_str(&server.to_string()) {
        response.headers.insert(PROXY_CHALLENGE, value);
    }
    if let Ok(value) = HeaderValue::from_str(words) {
        response.headers.insert(header::PROXY_AUTHENTICATE, value);
    }
    let no_store = HeaderValue::from_static("no-store");
    response.headers.insert(header::CACHE_CONTROL, no_store);
    *response.body.lock() = ResponseBody::Done(vec![]);
    response
}

/// [HTTP redirect fetch](https://fetch.spec.whatwg.org/#http-redirect-fetch)
#[async_recursion]
pub async fn http_redirect_fetch(
    fetch_params: &mut FetchParams,
    mut response: Response,
    cors_flag: bool,
    target: Target<'async_recursion>,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    let mut redirect_end_timer = RedirectEndTimer(Some(fetch_params.timing_info.clone()));

    // Step 1. Let request be fetchParams’s request.
    let request = &mut fetch_params.request;

    // Step 2. Let internalResponse be response, if response is not a filtered response; otherwise response’s internal response.
    assert!(response.return_internal);

    // Step 3. Let locationURL be internalResponse’s location URL given request’s current URL’s fragment.
    let location_url = location_url_for_response(&response, request.current_url().fragment());
    response.actual_response_mut().location_url = location_url.clone();

    let location_url = match location_url {
        // Step 4. If locationURL is null, then return response.
        None => return response,
        // Step 5. If locationURL is failure, then return a network error.
        Some(Err(err)) => {
            return Response::network_error(NetworkError::ResourceLoadError(
                "Location URL parse failure: ".to_owned() + &err,
            ));
        },
        // Step 6. If locationURL’s scheme is not an HTTP(S) scheme, then return a network error.
        // Sanderling: an extension can send the user to one of its pages.
        Some(Ok(url))
            if matches!(request.mode, RequestMode::Navigate) &&
                response
                    .actual_response()
                    .headers
                    .contains_key(EXTENSION_REDIRECT) =>
        {
            // The page at the new address is the one that asks for it.
            request.origin = Origin::Origin(url.origin());
            url
        },
        Some(Ok(url)) if !matches!(url.scheme(), "http" | "https") => {
            return Response::network_error(NetworkError::UnsupportedScheme);
        },
        // Sanderling: before anything is sent there.
        Some(Ok(url)) if context.may_follow.as_ref().is_some_and(|may| !may(&url)) => {
            return Response::network_error(NetworkError::ResourceLoadError(
                "This request may not be sent on to that address".into(),
            ));
        },
        Some(Ok(url)) => url,
    };

    // Step 1 of https://w3c.github.io/resource-timing/#dom-performanceresourcetiming-fetchstart
    // TODO: check origin and timing allow check
    // start_time should equal redirect_start if nonzero; else fetch_start
    // updates start_time only if redirect_start is nonzero (implying TAO)
    fetch_params.timing_info.set_attributes(&[
        ResourceAttribute::RedirectStart(RedirectStartValue::FetchStart),
        ResourceAttribute::FetchStart,
        ResourceAttribute::StartTime(ResourceTimeValue::FetchStart),
        ResourceAttribute::StartTime(ResourceTimeValue::RedirectStart),
    ]);

    request_filter::notify(Stage::BeforeRedirect, request, |moment| {
        describe(&response, moment);
        moment.redirect_url = Some(&location_url);
    });
    inspector::redirected(request, &response, &location_url);

    // Step 7: If request’s redirect count is 20, then return a network error.
    if request.redirect_count >= 20 {
        return Response::network_error(NetworkError::TooManyRedirects);
    }

    // Step 8: Increase request’s redirect count by 1.
    request.redirect_count += 1;

    // Step 9. If request’s mode is "cors", locationURL includes credentials,
    // and request’s origin is not same origin with locationURL’s origin, then return a network error.
    let has_credentials = has_credentials(&location_url);
    if request.mode == RequestMode::CorsMode {
        let same_origin = match request.origin {
            Origin::Origin(ref origin) => *origin == location_url.origin(),
            Origin::Client => panic!(
                "Request origin should not be client for {}",
                request.current_url()
            ),
        };
        if !same_origin && has_credentials {
            return Response::network_error(NetworkError::CorsCredentials);
        }
    }

    // Step 10. If request’s response tainting is "cors" and locationURL includes credentials, then return a network error.
    if cors_flag && has_credentials {
        return Response::network_error(NetworkError::CorsCredentials);
    }

    // Step 11: If internalResponse’s status is not 303, request’s body is non-null, and request’s
    // body’s source is null, then return a network error.
    if response.actual_response().status != StatusCode::SEE_OTHER &&
        request.body.as_ref().is_some_and(|b| b.source_is_null())
    {
        return Response::network_error(NetworkError::ConnectionFailure);
    }

    // Step 12. If one of the following is true
    if response
        .actual_response()
        .status
        .try_code()
        .is_some_and(|code| {
            // internalResponse’s status is 301 or 302 and request’s method is `POST`
            ((code == StatusCode::MOVED_PERMANENTLY || code == StatusCode::FOUND) &&
                request.method == Method::POST) ||
                // internalResponse’s status is 303 and request’s method is not `GET` or `HEAD`
                (code == StatusCode::SEE_OTHER &&
                    request.method != Method::HEAD &&
                    request.method != Method::GET)
        })
    {
        // Step 12.1. Set request’s method to `GET` and request’s body to null.
        request.method = Method::GET;
        request.body = None;
        // Step 12.2. For each headerName of request-body-header name, delete headerName from request’s header list.
        for name in REQUEST_BODY_HEADER_NAMES {
            request.headers.remove(name);
        }
    }

    // Step 13: If request’s current URL’s origin is not same origin with locationURL’s origin, then
    // for each headerName of CORS non-wildcard request-header name, delete headerName from
    // request’s header list.
    if location_url.origin() != request.current_url().origin() {
        // This list currently only contains the AUTHORIZATION header
        // https://fetch.spec.whatwg.org/#cors-non-wildcard-request-header-name
        request.headers.remove(AUTHORIZATION);
    }

    // Step 14: If request’s body is non-null, then set request’s body to the body of the result of
    // safely extracting request’s body’s source.
    if let Some(body) = request.body.as_mut() {
        body.extract_source();
    }

    // Steps 15-17 relate to timing, which is not implemented 1:1 with the spec.

    // Step 18: Append locationURL to request’s URL list.
    request
        .url_list
        .push(UrlWithBlobClaim::from_url_without_having_claimed_blob(
            location_url,
        ));

    // Step 19: Invoke set request’s referrer policy on redirect on request and internalResponse.
    set_requests_referrer_policy_on_redirect(request, response.actual_response());

    // Step 20: Let recursive be true.
    // Step 21: If request’s redirect mode is "manual", then...
    let recursive_flag = request.redirect_mode != RedirectMode::Manual;

    // Step 22: Return the result of running main fetch given fetchParams and recursive.
    let fetch_response = main_fetch(fetch_params, recursive_flag, target, done_chan, context).await;

    // TODO: timing allow check
    fetch_params
        .timing_info
        .set_attribute(ResourceAttribute::RedirectEnd(
            RedirectEndValue::ResponseEnd,
        ));
    redirect_end_timer.neuter();

    fetch_response
}

/// Sanderling: does for a page that goes on in another process what [`http_redirect_fetch`] does for
/// others.
pub(crate) fn note_page_redirect(
    request: &Request,
    response: &Response,
    to: &ServoUrl,
) -> Result<(), NetworkError> {
    if request.redirect_count >= 20 {
        return Err(NetworkError::TooManyRedirects);
    }
    let response = response.actual_response();
    let status = response.status.try_code();
    let has_new_source = request
        .body
        .as_ref()
        .is_none_or(|body| !body.source_is_null());
    if status != Some(StatusCode::SEE_OTHER) && !has_new_source {
        return Err(NetworkError::ConnectionFailure);
    }
    let keeps_body = match status {
        Some(StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND) => request.method != Method::POST,
        Some(StatusCode::SEE_OTHER) => matches!(request.method, Method::GET | Method::HEAD),
        _ => true,
    };
    let policy: ReferrerPolicy = response
        .headers
        .typed_get::<headers::ReferrerPolicy>()
        .into();
    let Some(page) = request.pipeline_id else {
        return Ok(());
    };
    let redirect = PageRedirect {
        url: to.clone(),
        referrer: match &request.referrer {
            Referrer::NoReferrer => None,
            Referrer::Client(url) | Referrer::ReferrerUrl(url) => Some(url.clone()),
        },
        referrer_policy: match policy {
            ReferrerPolicy::EmptyString => request.referrer_policy,
            policy => policy,
        },
        keeps_body,
        url_list: request.url_list.clone(),
    };
    page_redirects::note(page, redirect);
    Ok(())
}

/// Changed for Sanderling: the part about proxies that ask for a name and a password is out here, so
/// that it is not in itself when they ask again.
async fn http_network_or_cache_fetch(
    fetch_params: &mut FetchParams,
    authentication_fetch_flag: bool,
    cors_flag: bool,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    let mut response = http_network_or_cache_fetch_once(
        fetch_params,
        authentication_fetch_flag,
        cors_flag,
        done_chan,
        context,
    )
    .await;

    // Step 15. If response’s status is 407, then:
    // Only if it is from a proxy that is in use. A site could get at the
    // password for the proxy otherwise. It is kept for the proxy, and not for the site.
    let mut tries = 0;
    while response.status == StatusCode::PROXY_AUTHENTICATION_REQUIRED &&
        !is_early_page(&fetch_params.request) &&
        let Some(server) = challenger(&response)
    {
        let words = response.headers.get(header::PROXY_AUTHENTICATE);
        let words = words.and_then(|words| words.to_str().ok()).unwrap_or_default();
        let words = words.to_owned();
        let refuse = || {
            Response::network_error(NetworkError::HttpError(
                proxy::Failure {
                    server: server.clone(),
                    reason: proxy::Reason::NeedsSignIn(words.clone()),
                }
                .to_string(),
            ))
        };
        let request = &mut fetch_params.request;
        // The body cannot be sent twice.
        let is_gone = (request.body.as_ref()).is_some_and(|body| body.source_is_null());
        tries += 1;
        if is_gone || tries > MOST_PROXY_SIGN_INS || !proxy::takes_basic(&words) {
            return refuse();
        }

        // Step 15.4 Prompt the end user as appropriate in request’s window
        // window and store the result as a proxy-authentication entry.
        let Some(credentials) = context
            .state
            .request_authentication(request, &response, Some(&server))
            .await
        else {
            return refuse();
        };
        proxy::set_credentials(&server, Some((credentials.username, credentials.password)));

        // Make sure this is set to None,
        // since we're about to start a new `http_network_or_cache_fetch`.
        *done_chan = None;

        // Step 15.5 Set response to the result of running HTTP-network-or-cache fetch given fetchParams.
        response = http_network_or_cache_fetch_once(
            fetch_params,
            authentication_fetch_flag,
            cors_flag,
            done_chan,
            context,
        )
        .await;
    }

    response
}

/// [HTTP network or cache fetch](https://fetch.spec.whatwg.org/#concept-http-network-or-cache-fetch)
#[async_recursion]
#[servo_tracing::instrument(skip_all,fields(url=fetch_params.request.url().as_str()))]
async fn http_network_or_cache_fetch_once(
    fetch_params: &mut FetchParams,
    authentication_fetch_flag: bool,
    cors_flag: bool,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    // Step 2. Let httpFetchParams be null.
    let http_fetch_params: &mut FetchParams;
    let mut fetch_params_copy: FetchParams;

    // Step 3. Let httpRequest be null. (See step 8 for initialization)

    // Step 4. Let response be null.
    let mut response: Option<Response> = None;

    // Step 7. Let the revalidatingFlag be unset.
    let mut revalidating_flag = false;

    // TODO(#33616): Step 8. Run these steps, but abort when fetchParams is canceled:
    // Step 8.1. If request’s traversable for user prompts is "no-traversable"
    // and request’s redirect mode is "error", then set httpFetchParams to fetchParams and httpRequest to request.
    let http_request = if fetch_params.request.traversable_for_user_prompts ==
        TraversableForUserPrompts::NoTraversable &&
        fetch_params.request.redirect_mode == RedirectMode::Error
    {
        http_fetch_params = fetch_params;
        &mut http_fetch_params.request
    }
    // Step 8.2 Otherwise:
    else {
        // Step 8.2.1 - 8.2.3: Set httpRequest to a clone of request
        // and Set httpFetchParams to a copy of fetchParams.
        fetch_params_copy = std::mem::replace(
            fetch_params,
            FetchParams::new(
                fetch_params.request.clone(),
                fetch_params.timing_info.clone(),
            ),
        );
        http_fetch_params = &mut fetch_params_copy;

        &mut http_fetch_params.request
    };

    // Step 8.3: Let includeCredentials be true if one of:
    let include_credentials = match http_request.credentials_mode {
        // request’s credentials mode is "include"
        CredentialsMode::Include => true,
        // request’s credentials mode is "same-origin" and request’s response tainting is "basic"
        CredentialsMode::CredentialsSameOrigin
            if http_request.response_tainting == ResponseTainting::Basic =>
        {
            true
        },
        _ => false,
    };

    // Step 8.4: If Cross-Origin-Embedder-Policy allows credentials with request returns false, then
    // set includeCredentials to false.
    let include_credentials =
        include_credentials && !http_request.embedder_policy_forbids_credentials();

    // Step 8.5 Let contentLength be httpRequest’s body’s length, if httpRequest’s body is non-null;
    // otherwise null.
    let content_length = http_request
        .body
        .as_ref()
        .and_then(|body| body.len().map(|size| size as u64));

    // Step 8.6 Let contentLengthHeaderValue be null.
    let mut content_length_header_value = None;

    // Step 8.7 If httpRequest’s body is null and httpRequest’s method is `POST` or `PUT`,
    // then set contentLengthHeaderValue to `0`.
    if http_request.body.is_none() && matches!(http_request.method, Method::POST | Method::PUT) {
        content_length_header_value = Some(0);
    }

    // Step 8.8 If contentLength is non-null, then set contentLengthHeaderValue to contentLength,
    // serialized and isomorphic encoded.
    // NOTE: The header will later be serialized using HeaderMap::typed_insert
    if let Some(content_length) = content_length {
        content_length_header_value = Some(content_length);
    };

    // Step 8.9 If contentLengthHeaderValue is non-null, then append (`Content-Length`, contentLengthHeaderValue)
    // to httpRequest’s header list.
    if let Some(content_length_header_value) = content_length_header_value {
        http_request
            .headers
            .typed_insert(ContentLength(content_length_header_value));
    }

    // Step 8.10 If contentLength is non-null and httpRequest’s keepalive is true, then:
    if http_request.keep_alive &&
        let Some(content_length) = content_length
    {
        // Step 8.10.1. Let inflightKeepaliveBytes be 0.
        // Step 8.10.2. Let group be httpRequest’s client’s fetch group.
        // Step 8.10.3. Let inflightRecords be the set of fetch records
        // in group whose request’s keepalive is true and done flag is unset.
        // Step 8.10.4. For each fetchRecord of inflightRecords:
        // Step 8.10.4.1. Let inflightRequest be fetchRecord’s request.
        // Step 8.10.4.2. Increment inflightKeepaliveBytes by inflightRequest’s body’s length.
        //
        // Changed for Sanderling: only what the page has sent before this one. Later ones must not
        // keep it from going out.
        let in_flight_keep_alive_bytes: u64 = http_request
            .pipeline_id
            .and_then(|page| {
                let records = context.in_flight_keep_alive_records.lock();
                let earlier = records
                    .get(&page)?
                    .iter()
                    .take_while(|record| record.request_id != http_request.id);
                Some(earlier.map(|record| record.keep_alive_body_length).sum())
            })
            .unwrap_or_default();
        // Step 8.10.5. If the sum of contentLength and inflightKeepaliveBytes is greater than 64 kibibytes, then return a network error.
        if content_length + in_flight_keep_alive_bytes > 64 * 1024 {
            return Response::network_error(NetworkError::TooManyInFlightKeepAliveRequests);
        }
    }

    // Step 8.11: If httpRequest’s referrer is a URL, then:
    match http_request.referrer {
        Referrer::ReferrerUrl(ref http_request_referrer) |
        Referrer::Client(ref http_request_referrer) => {
            // Step 8.11.1: Let referrerValue be httpRequest’s referrer, serialized and isomorphic
            // encoded.
            if let Ok(referer) = http_request_referrer.as_str().parse::<Referer>() {
                // Step 8.11.2: Append (`Referer`, referrerValue) to httpRequest’s header list.
                http_request.headers.typed_insert(referer);
            } else {
                // This error should only happen in cases where hyper and rust-url disagree
                // about how to parse a referer.
                // https://github.com/servo/servo/issues/24175
                error!("Failed to parse {} as referrer", http_request_referrer);
            }
        },
        _ => {},
    };

    // Step 8.12 Append a request `Origin` header for httpRequest.
    append_a_request_origin_header(http_request);

    // Step 8.13 Append the Fetch metadata headers for httpRequest.
    append_the_fetch_metadata_headers(http_request);

    // Step 8.14: If httpRequest’s initiator is "prefetch", then set a structured field value given
    // (`Sec-Purpose`, the token "prefetch") in httpRequest’s header list.
    if http_request.initiator == Initiator::Prefetch &&
        let Ok(value) = HeaderValue::from_str("prefetch")
    {
        http_request.headers.insert("Sec-Purpose", value);
    }
    // Added for Sanderling: a page that nobody has opened yet may not do everything.
    if let Some(page) = prepared::of(http_request.target_webview_id) &&
        !page.may_send(http_request)
    {
        return Response::network_error(NetworkError::LoadCancelled);
    }

    // Step 8.15: If httpRequest’s header list does not contain `User-Agent`, then user agents
    // should append (`User-Agent`, default `User-Agent` value) to httpRequest’s header list.
    if !http_request.headers.contains_key(header::USER_AGENT) {
        http_request
            .headers
            .typed_insert::<UserAgent>(context.user_agent.parse().unwrap());
    }

    // Added for Sanderling: <https://w3c.github.io/gpc/#the-sec-gpc-header-field-for-http-requests>
    if page_policies::sends_privacy_control(http_request.pipeline_id) {
        http_request.headers.insert("Sec-GPC", HeaderValue::from_static("1"));
    }

    // Steps 8.16 to 8.18
    append_cache_data_to_headers(http_request);

    // Step 8.19: If httpRequest’s header list contains `Range`, then append (`Accept-Encoding`,
    // `identity`) to httpRequest’s header list.
    if http_request.headers.contains_key(header::RANGE) &&
        let Ok(value) = HeaderValue::from_str("identity")
    {
        http_request.headers.insert("Accept-Encoding", value);
    }

    // Step 8.20: Modify httpRequest’s header list per HTTP. Do not append a given header if
    // httpRequest’s header list contains that header’s name.
    // `Accept`, `Accept-Charset`, and `Accept-Language` must not be included at this point.
    http_request.headers.remove(header::HOST);
    // unlike http_loader, we should not set the accept header here
    set_default_accept_encoding(&mut http_request.headers);
    set_default_priority(http_request);

    let current_url = http_request.current_url();

    // Step 8.21: If includeCredentials is true, then:
    // TODO some of this step can't be implemented yet
    if include_credentials {
        // Substep 1
        // TODO http://mxr.mozilla.org/servo/source/components/net/http_loader.rs#504
        // XXXManishearth http_loader has block_cookies: support content blocking here too
        let cookie_context = CookieContext::for_request(http_request);
        // Changed for Sanderling.
        let headers = &mut http_request.headers;
        if let Some(page) = prepared::of(http_request.target_webview_id) {
            page.with_cookies(&context.state, |jar| {
                set_request_cookies(&current_url, headers, jar, &cookie_context)
            });
        } else {
            let mut jar = context.state.cookie_jar.write();
            set_request_cookies(&current_url, headers, &mut jar, &cookie_context);
        }
        // Substep 2
        if !http_request.headers.contains_key(header::AUTHORIZATION) {
            // Substep 3
            let mut authorization_value = None;

            // Substep 4
            if let Some(basic) = auth_from_cache(&context.state.auth_cache, &current_url.origin()) &&
                (!http_request.use_url_credentials || !has_credentials(&current_url))
            {
                authorization_value = Some(basic);
            }

            // Substep 5
            if authentication_fetch_flag &&
                authorization_value.is_none() &&
                has_credentials(&current_url)
            {
                authorization_value = Some(Authorization::basic(
                    current_url.username(),
                    current_url.password().unwrap_or(""),
                ));
            }

            // Substep 6
            if let Some(basic) = authorization_value {
                http_request.headers.typed_insert(basic);
            }
        }
    }

    // TODO(#33616) Step 8.22 If there’s a proxy-authentication entry, use it as appropriate.

    // Added for Sanderling: do not ask for the same twice at the same time.
    let first_request = if http_request.method == Method::GET &&
        matches!(
            http_request.cache_mode,
            CacheMode::Default | CacheMode::ForceCache
        ) &&
        !http_request.headers.contains_key(header::RANGE) &&
        !http_request.headers.contains_key(header::AUTHORIZATION)
    {
        context
            .state
            .http_cache
            .first_request_or_wait(CacheKey::new(http_request))
            .await
    } else {
        None
    };

    let should_wait = {
        // Enter critical section on cache entry.
        let mut cache_guard = block_for_cache_ready(
            context,
            http_request,
            done_chan,
            &mut revalidating_flag,
            &mut response,
        )
        .await;

        // TODO(#33616): Step 9. If aborted, then return the appropriate network error for fetchParams.

        // Step 10. If response is null, then:
        if response.is_none() {
            // Step 10.1 If httpRequest’s cache mode is "only-if-cached", then return a network error.
            if http_request.cache_mode == CacheMode::OnlyIfCached {
                // Exit critical section of cache entry.
                return Response::network_error(NetworkError::CacheError);
            }

            // Step 10.2 Let forwardResponse be the result of running HTTP-network fetch given httpFetchParams,
            // includeCredentials, and isNewConnectionFetch.
            drop(cache_guard);
            // Added for Sanderling.
            wait_for_more_important_files(http_request).await;

            let forward_response =
                http_network_fetch(http_fetch_params, include_credentials, done_chan, context)
                    .await;

            let http_request = &mut http_fetch_params.request;
            let request_key = CacheKey::new(http_request);
            cache_guard = context
                .state
                .http_cache
                .get_or_guard(request_key.clone())
                .await;
            // Step 10.3 If httpRequest’s method is unsafe and forwardResponse’s status is in the range 200 to 399,
            // inclusive, invalidate appropriate stored responses in httpCache, as per the
            // "Invalidating Stored Responses" chapter of HTTP Caching, and set storedResponse to null.
            if forward_response.status.in_range(200..=399) && !http_request.method.is_safe() {
                if let Some(guard) = cache_guard.try_as_mut() {
                    invalidate_cached_resources(guard);
                }
                context
                    .state
                    .http_cache
                    .invalidate_related_urls(http_request, &forward_response, &request_key)
                    .await;
            }

            // Step 10.4 If the revalidatingFlag is set and forwardResponse’s status is 304, then:
            if revalidating_flag && forward_response.status == StatusCode::NOT_MODIFIED {
                // Ensure done_chan is None,
                // since the network response will be replaced by the revalidated stored one.
                *done_chan = None;
                if let Some(guard) = cache_guard.try_as_mut() {
                    response = refresh(http_request, forward_response.clone(), done_chan, guard);
                }

                match &mut response {
                    Some(response) => {
                        response.cache_state = CacheState::Validated;
                    },
                    // The validated entry was no longer in the cache when we expected it to be.
                    None => {
                        *done_chan = None;
                        return Response::network_error(NetworkError::CacheError);
                    },
                }
            }

            // Step 10.5 If response is null, then:
            if response.is_none() {
                // Step 10.5.1 Set response to forwardResponse.
                let forward_response = response.insert(forward_response);

                // Per https://httpwg.org/specs/rfc9111.html#response.cacheability we must not cache responses
                // if the No-Store directive is present
                // Changed for Sanderling: nor for a page that nobody has opened yet.
                if http_request.cache_mode != CacheMode::NoStore &&
                    prepared::of(http_request.target_webview_id).is_none()
                {
                    // Step 10.5.2 Store httpRequest and forwardResponse in httpCache, as per the
                    //             "Storing Responses in Caches" chapter of HTTP Caching.
                    cache_guard.insert(http_request, forward_response);
                }
            }
            false
        } else {
            true
        }
    }; // Exit Critical Section on cache entry
    drop(first_request);

    // Added for Sanderling: nobody reads what comes with an answer that only names another address.
    let goes_on = http_fetch_params.request.redirect_mode == RedirectMode::Follow &&
        response.as_ref().is_some_and(|response| {
            response.status.try_code().is_some_and(is_redirect_status) &&
                response.headers.contains_key(header::LOCATION)
        });
    if goes_on && should_wait {
        *done_chan = None;
    } else if should_wait {
        // If the cache constructed a response, and that is still receiving from the network,
        // we must wait for it to finish in case it is still receiving from the network.
        // Note: this means only the fetch from which the original network response originated
        // will be able to stream it; all others receive a cached response in one chunk.
        let waits = done_chan.is_some();
        wait_for_inflight_requests(done_chan, &mut response).await;
        // Sanderling: the other request ended before everything had come, so this one asks itself. The cache no
        // longer answers with what that one got.
        if waits &&
            response
                .as_ref()
                .is_some_and(|response| response.aborted.load(Ordering::Acquire))
        {
            return http_network_or_cache_fetch_once(
                fetch_params,
                authentication_fetch_flag,
                cors_flag,
                done_chan,
                context,
            )
            .await;
        }
    }

    let http_request = &mut http_fetch_params.request;
    let mut response = response.unwrap();

    // Added for Sanderling.
    if let Some(page) = prepared::of(http_request.target_webview_id) {
        page.look_at(http_request, response.status.raw_code(), &response.headers);
        if response.status.try_code() == Some(StatusCode::UNAUTHORIZED) {
            // Nobody may be asked for a password.
            return response;
        }
    }

    // Step 11. Set response’s URL list to a clone of httpRequest’s URL list.
    response.url_list = http_request
        .url_list
        .iter()
        .map(|claimed_url| claimed_url.url())
        .collect();

    // Step 12. If httpRequest’s header list contains `Range`, then set response’s range-requested flag.
    if http_request.headers.contains_key(RANGE) {
        response.range_requested = true;
    }

    // Step 13. Set response’s request-includes-credentials to includeCredentials.
    response.request_includes_credentials = include_credentials;

    // Step 14. If response’s status is 401, httpRequest’s response tainting is not "cors",
    // includeCredentials is true, and request’s window is an environment settings object, then:
    // TODO(#33616): Figure out what to do with request window objects
    // NOTE: Requiring a WWW-Authenticate header here is ad-hoc, but seems to match what other browsers are
    // doing. See Step 14.1.
    if response.status.try_code() == Some(StatusCode::UNAUTHORIZED) &&
        !cors_flag &&
        include_credentials &&
        response.headers.contains_key(WWW_AUTHENTICATE) &&
        // Added for Sanderling: nobody has opened this page yet.
        !is_early_page(&fetch_params.request)
    {
        // TODO: Step 14.1 Spec says requires testing on multiple WWW-Authenticate headers

        let request = &mut fetch_params.request;

        // Step 14.2 If request’s body is non-null, then:
        // “If request’s body’s source is null, then return a network error.”
        if request
            .body
            .as_ref()
            .is_some_and(|body| body.source_is_null())
        {
            return Response::network_error(NetworkError::ConnectionFailure);
        }

        // Step 14.3 If request’s use-URL-credentials flag is unset or isAuthenticationFetch is true, then:
        if !request.use_url_credentials || authentication_fetch_flag {
            let answer = context
                .state
                .request_authentication(request, &response, None)
                .await;
            // Changed for Sanderling: Servo put the name and the password into the address, where
            // the page could read them, and asked again for every page of the site.
            let key = request
                .current_url()
                .origin()
                .ascii_serialization()
                .into_owned();
            let Some(credentials) = answer else {
                // Those that were kept did not work either.
                context.state.auth_cache.write().entries.remove(&key);
                return response;
            };
            let url = request.current_url_mut();
            let _ = url.set_username("");
            let _ = url.set_password(None);
            context.state.auth_cache.write().entries.insert(
                key,
                AuthCacheEntry {
                    user_name: credentials.username,
                    password: credentials.password,
                },
            );
        }

        // Make sure this is set to None,
        // since we're about to start a new `http_network_or_cache_fetch`.
        *done_chan = None;

        // Step 14.4 Set response to the result of running HTTP-network-or-cache fetch given fetchParams and true.
        response = http_network_or_cache_fetch(
            fetch_params,
            true, /* authentication flag */
            cors_flag,
            done_chan,
            context,
        )
        .await;
    }

    // Step 15. If response’s status is 407, then:
    // Changed for Sanderling: see `http_network_or_cache_fetch`.

    // TODO(#33616): Step 16. If all of the following are true:
    // * response’s status is 421
    // * isNewConnectionFetch is false
    // * request’s body is null, or request’s body is non-null and request’s body’s source is non-null
    // then: [..]

    // Step 17. If isAuthenticationFetch is true, then create an authentication entry for request and the given realm.
    if authentication_fetch_flag {
        // TODO(#33616)
    }

    // Step 18. Return response.
    response
}

/// If the cache is not ready to construct a response, wait.
///
/// The cache is not ready if a previous fetch checked the cache, found nothing,
/// and moved on to a network fetch, and hasn't updated the cache yet with a pending resource.
///
/// Note that this is a different workflow from the one involving `wait_for_cached_response`.
/// That one happens when a fetch gets a cache hit, and the resource is pending completion from the network.
#[servo_tracing::instrument(skip_all)]
async fn block_for_cache_ready<'a>(
    context: &'a FetchContext,
    http_request: &mut Request,
    done_chan: &mut DoneChannel,
    revalidating_flag: &mut bool,
    response: &mut Option<Response>,
) -> CachedResourcesOrGuard<'a> {
    let entry_key = CacheKey::new(http_request);
    let guard_result = context.state.http_cache.get_or_guard(entry_key).await;

    match guard_result {
        CachedResourcesOrGuard::Guard(_) => {
            *done_chan = None;
        },
        CachedResourcesOrGuard::Value(ref cached_resources) => {
            // TODO(#33616): Step 8.23 Set httpCache to the result of determining the
            // HTTP cache partition, given httpRequest.
            // Step 8.25.1 Set storedResponse to the result of selecting a response from the httpCache,
            //              possibly needing validation, as per the "Constructing Responses from Caches"
            //              chapter of HTTP Caching, if any.
            let stored_response = construct_response(http_request, done_chan, cached_resources);
            // Step 8.25.2 If storedResponse is non-null, then:
            if let Some(response_from_cache) = stored_response {
                let validation_status = &response_from_cache.validation_status;
                let revalidation_guard = &response_from_cache.revalidation_guard;

                // Substep 1, 2, 3, 4
                let (cached_response, needs_synchronous_revalidation) =
                    match (http_request.cache_mode, &http_request.mode) {
                        (CacheMode::ForceCache, _) => (Some(response_from_cache.response), false),
                        (CacheMode::OnlyIfCached, &RequestMode::SameOrigin) => {
                            (Some(response_from_cache.response), false)
                        },
                        (CacheMode::OnlyIfCached, _) |
                        (CacheMode::NoStore, _) |
                        (CacheMode::Reload, _) => (None, false),
                        (_, _) => (
                            Some(response_from_cache.response),
                            *validation_status ==
                                (ValidationStatus::Stale {
                                    revalidate_in_background: false,
                                }),
                        ),
                    };

                if needs_synchronous_revalidation {
                    *revalidating_flag = true;
                    let response_headers = &cached_response
                        .as_ref()
                        .expect("needs_synchronous_revalidation implies a cached response")
                        .headers;
                    // Substep 5
                    if let Some(http_date) = response_headers.typed_get::<LastModified>() {
                        let http_date: SystemTime = http_date.into();
                        http_request
                            .headers
                            .typed_insert(IfModifiedSince::from(http_date));
                    }
                    if let Some(entity_tag) = response_headers.get(header::ETAG) {
                        http_request
                            .headers
                            .insert(header::IF_NONE_MATCH, entity_tag.clone());
                    }
                } else {
                    // Substep 6
                    // If it's a stale-while-revalidate response, also refresh it in the background.
                    let revalidate_in_background = *validation_status ==
                        (ValidationStatus::Stale {
                            revalidate_in_background: true,
                        });
                    if revalidate_in_background && cached_response.is_some() {
                        spawn_stale_while_revalidate(
                            context,
                            http_request,
                            revalidation_guard.clone(),
                        );
                    }
                    *response = cached_response;
                    if let Some(response) = response {
                        response.cache_state = CacheState::Local;
                    }
                }
                if response.is_none() {
                    // Ensure the done chan is not set if we're not using the cached response,
                    // as the cache might have set it to Some if it constructed a pending response.
                    *done_chan = None;
                }
            }
        },
    }
    guard_result
}

/// The cached (stale) response has already been returned to the caller; here we
/// fire off an independent fetch whose only purpose is to refresh the stored response.
fn spawn_stale_while_revalidate(
    context: &FetchContext,
    http_request: &Request,
    revalidation_guard: StdArc<AtomicBool>,
) {
    // Only proceed if we are the one who flips the guard from `false` to `true`.
    if revalidation_guard
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    // By setting `CacheMode::NoCache` to the cloned request,
    // we ensure that the background revalidation fetch will always go to the network, and preventing an inifinite loop.
    let mut revalidation_request = http_request.clone();
    // Sanderling: it is a request of its own, and can take longer than this one.
    revalidation_request.id = Default::default();
    revalidation_request.cache_mode = CacheMode::NoCache;

    // A background revalidation must not itself spin up service workers
    revalidation_request.service_workers_mode = ServiceWorkersMode::None;

    let context = context.clone();
    debug!(
        "spawning stale-while-revalidate background revalidation for {:?}",
        revalidation_request.current_url()
    );
    spawn_task(async move {
        let mut target = DiscardFetch;

        let _ = fetch(revalidation_request, &mut target, &context).await;
        revalidation_guard.store(false, Ordering::Release);
    });
}

/// Added for Sanderling: whether something can be shown when its connection ended too early, as in other
/// browsers. A script or a stylesheet would do something else than its author wrote.
fn makes_do_with_a_part(destination: Destination, headers: &HeaderMap) -> bool {
    matches!(
        destination,
        Destination::Document |
            Destination::Frame |
            Destination::IFrame |
            Destination::Embed |
            Destination::Object |
            Destination::Image |
            Destination::Audio |
            Destination::Video |
            Destination::Track
    ) ||
        // `EventSource` connects again when its answer ends, which it always does like this.
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| {
                let kind = kind.split(';').next().unwrap_or_default().trim();
                kind.eq_ignore_ascii_case("text/event-stream")
            })
}

/// Added for Sanderling: see [`wait_for_inflight_requests`].
const BODY_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Wait for a cached response from channel.
/// Happens when a fetch gets a cache hit, and the resource is pending completion from the network.
async fn wait_for_inflight_requests(done_chan: &mut DoneChannel, response: &mut Option<Response>) {
    if let Some(ref mut ch) = *done_chan {
        // The cache constructed a response with a body of ResponseBody::Receiving.
        // We wait for the response in the cache to "finish",
        // with a body of either Done or Cancelled.
        assert!(response.is_some());

        // Changed for Sanderling: also look at the body itself. Nobody says that it is complete if the fetch that it
        // comes from has gone on to another address, or has ended with an error for its own page only.
        let body = response.as_ref().unwrap().actual_response().body.clone();
        loop {
            let news = match timeout(BODY_CHECK_INTERVAL, ch.1.recv()).await {
                Ok(news) => news,
                Err(_) if matches!(*body.lock(), ResponseBody::Receiving(_)) => continue,
                Err(_) => break,
            };
            match news {
                Some(Data::ContentLength(_)) | Some(Data::Payload(_)) | Some(Data::Error(_)) => {},
                Some(Data::Done) => break, // Return the full response as if it was initially cached as such.
                Some(Data::Cancelled) => {
                    // The response was cancelled while the fetch was ongoing.
                    break;
                },
                None => panic!("HTTP cache should always send Done or Cancelled"),
            }
        }
    }
    // Set done_chan back to None, it's cache-related usefulness ends here.
    *done_chan = None;
}

/// <https://fetch.spec.whatwg.org/#cross-origin-resource-policy-check>
///
/// This is obtained from [cross_origin_resource_policy_check]
#[derive(PartialEq)]
pub(crate) enum CrossOriginResourcePolicy {
    Allowed,
    Blocked,
}

pub(crate) enum ForNavigation {
    Yes,
    No,
}

/// <https://fetch.spec.whatwg.org/#cross-origin-resource-policy-check>
///
/// Changed for Sanderling: takes the policy of the client instead of the client, as that of a page
/// in a frame is the page around it, which has not asked for it if the frame navigates itself.
pub(crate) fn cross_origin_resource_policy_check(
    origin: &Origin,
    embedder_policy: EmbedderPolicyValue,
    response: &Response,
    for_navigation: ForNavigation,
) -> CrossOriginResourcePolicy {
    // Step 1. Set forNavigation to false if it is not given.
    //
    // That's the default value of the enum

    // Step 2. Let embedderPolicy be settingsObject’s policy container’s embedder policy.

    // Step 3. If the cross-origin resource policy internal check with origin, "unsafe-none",
    // response, and forNavigation returns blocked, then return blocked.
    if cross_origin_resource_policy_internal_check(
        origin,
        EmbedderPolicyValue::UnsafeNone,
        response,
        &for_navigation,
    ) == CrossOriginResourcePolicy::Blocked
    {
        return CrossOriginResourcePolicy::Blocked;
    }

    // TODO Step 4. If the cross-origin resource policy internal check with origin,
    // embedderPolicy’s report only value, response, and forNavigation returns blocked, then queue
    // a cross-origin embedder policy CORP violation report with response, settingsObject,
    // destination, and true.

    // Step 5. If the cross-origin resource policy internal check with origin, embedderPolicy’s
    // value, response, and forNavigation returns allowed, then return allowed.
    if cross_origin_resource_policy_internal_check(
        origin,
        embedder_policy,
        response,
        &for_navigation,
    ) == CrossOriginResourcePolicy::Allowed
    {
        return CrossOriginResourcePolicy::Allowed;
    }

    // TODO Step 6. Queue a cross-origin embedder policy CORP violation report with response,
    // settingsObject, destination, and false.

    // Step 7. Return blocked.
    CrossOriginResourcePolicy::Blocked
}

/// <https://fetch.spec.whatwg.org/#cross-origin-resource-policy-internal-check>
fn cross_origin_resource_policy_internal_check(
    origin: &Origin,
    embedder_policy_value: EmbedderPolicyValue,
    response: &Response,
    for_navigation: &ForNavigation,
) -> CrossOriginResourcePolicy {
    // Step 1. If forNavigation is true and embedderPolicyValue is "unsafe-none", then return allowed.
    if let ForNavigation::Yes = for_navigation &&
        let EmbedderPolicyValue::UnsafeNone = embedder_policy_value
    {
        return CrossOriginResourcePolicy::Allowed;
    }

    // Step 2. Let policy be the result of getting `Cross-Origin-Resource-Policy` from response’s header list.
    let policy = response
        .headers
        .get(HeaderName::from_static("cross-origin-resource-policy"))
        .and_then(|h| h.to_str().ok());

    // Step 3. If policy is neither `same-origin`, `same-site`, nor `cross-origin`, then set policy to null.
    let policy = policy
        .filter(|&s| s == "same-origin" || s == "same-site" || s == "cross-origin")
        // Step 4. If policy is null, then switch on embedderPolicyValue:
        .or(match embedder_policy_value {
            // Do nothing.
            EmbedderPolicyValue::UnsafeNone => None,
            // Set policy to `same-origin`.
            EmbedderPolicyValue::RequireCorp => Some("same-origin"),
            // Set policy to `same-origin` if: response’s request-includes-credentials is true, or
            // forNavigation is true.
            EmbedderPolicyValue::Credentialless => (response.request_includes_credentials ||
                matches!(for_navigation, ForNavigation::Yes))
            .then_some("same-origin"),
        });

    // Step 5. Switch on policy:
    match policy {
        Some("same-origin") => {
            // If origin is same origin with response’s URL’s origin, then return allowed.
            if let Origin::Origin(request_origin) = origin &&
                response
                    .url()
                    .is_some_and(|url| request_origin == &url.origin())
            {
                return CrossOriginResourcePolicy::Allowed;
            }

            // Otherwise, return blocked.
            CrossOriginResourcePolicy::Blocked
        },
        Some("same-site") => {
            if let Some(response_url) = response.url() {
                // If all of the following are true
                // origin is schemelessly same site with response’s URL’s origin
                // origin’s scheme is "https" or response’s URL’s scheme is not "https"
                if let Origin::Origin(request_origin) = origin &&
                    is_schemelessy_same_site(request_origin, &response_url.origin()) &&
                    (request_origin.scheme() == Some("https") ||
                        response_url.scheme() != "https")
                {
                    return CrossOriginResourcePolicy::Allowed;
                }
            }
            // Otherwise, return blocked.
            CrossOriginResourcePolicy::Blocked
        },
        // null / 'cross-origin'
        // Return allowed.
        _ => CrossOriginResourcePolicy::Allowed,
    }
}

// Convenience struct that implements Done, for setting responseEnd on function return
struct ResponseEndTimer(Option<ResourceFetchTimingContainer>);

impl ResponseEndTimer {
    fn neuter(&mut self) {
        self.0 = None;
    }
}

impl Drop for ResponseEndTimer {
    fn drop(&mut self) {
        let ResponseEndTimer(resource_fetch_timing_opt) = self;

        resource_fetch_timing_opt.as_ref().map_or((), |t| {
            t.set_attribute(ResourceAttribute::ResponseEnd);
        })
    }
}

/// [HTTP network fetch](https://fetch.spec.whatwg.org/#http-network-fetch)
#[servo_tracing::instrument(skip_all,fields(url=fetch_params.request.url().as_str()))]
async fn http_network_fetch(
    fetch_params: &mut FetchParams,
    credentials_flag: bool,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    let mut response_end_timer = ResponseEndTimer(Some(fetch_params.timing_info.clone()));

    // Step 1: Let request be fetchParams’s request.
    let request = &mut fetch_params.request;

    // TODO Step 2. If request’s client is offline, then return a network error.

    // TODO Step 3. Let response be null.

    // TODO Step 4. Let timingInfo be fetchParams’s timing info.

    // TODO Step 5. Let networkPartitionKey be the result of determining the network partition key
    // given request.

    let url = request.current_url();
    let request_id = request.id.0;
    if log_enabled!(log::Level::Info) {
        info!("{:?} request for {}", request.method, url);
        for header in request.headers.iter() {
            debug!(" - {:?}", header);
        }
    }

    // Sanderling: an extension may change the headers. Nobody is told about the browser's own
    // question to another site whether it allows a request.
    let is_preflight = request.method == Method::OPTIONS &&
        request.headers.contains_key(ACCESS_CONTROL_REQUEST_METHOD);
    if !is_preflight {
        let reply = request_filter::tell(Stage::BeforeSendHeaders, request, |moment| {
            moment.headers = Some(&moment.request.headers);
        })
        .await;
        if !matches!(reply.action, Action::Continue) {
            return Response::network_error(request_filter::blocked());
        }
        if let Some(headers) = reply.headers {
            request.headers = headers;
        }
        request_filter::notify(Stage::SendHeaders, request, |moment| {
            moment.headers = Some(&moment.request.headers);
        });
        inspector::sent(request);
    }

    // The receiver will receive true if there has been an error streaming the request body.
    let (fetch_terminated_sender, mut fetch_terminated_receiver) = unbounded_channel();

    let body = request.body.as_ref().map(|body| body.clone_stream());

    if body.is_none() {
        // There cannot be an error streaming a non-existent body.
        // However in such a case the channel will remain unused
        // and drop inside `obtain_response`.
        // Send the confirmation now, ensuring the receiver will not dis-connect first.
        let _ = fetch_terminated_sender.send(false);
    }

    // Step 6. Let newConnection be "yes" if forceNewConnection is true; otherwise "no".

    // Step 7. Switch on request’s mode:
    let (response_stream, msg) = match &request.mode {
        // Let connection be the result of obtaining a WebSocket connection, given request’s current URL.
        RequestMode::WebSocket {
            protocols,
            original_url: _,
        } => {
            // https://fetch.spec.whatwg.org/#websocket-opening-handshake

            let (resource_event_sender, dom_action_receiver) = {
                let mut websocket_chan = context.websocket_chan.as_ref().unwrap().lock();
                (
                    websocket_chan.sender.clone(),
                    websocket_chan.receiver.take().unwrap(),
                )
            };

            let mut tls_config = create_tls_config(
                context.ca_certificates.clone(),
                context.ignore_certificate_errors,
                context.state.override_manager.clone(),
            );
            tls_config.alpn_protocols = vec!["http/1.1".into()];

            let response = match start_websocket(
                context.state.clone(),
                resource_event_sender,
                protocols,
                request,
                tls_config,
                dom_action_receiver,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Response::network_error(NetworkError::WebsocketConnectionFailure(
                        format!("{error:?}"),
                    ));
                },
            };

            let response = response.map(|r| match r {
                Some(body) => Full::from(body).map_err(|_| unreachable!()).boxed(),
                None => http_body_util::Empty::new()
                    .map_err(|_| unreachable!())
                    .boxed(),
            });
            (Decoder::detect(response, url.is_secure_scheme()), None)
        },
        // Let connection be the result of obtaining a connection, given networkPartitionKey,
        // request’s current URL, includeCredentials, and newConnection.
        _ => {
            // Sanderling: each way to the internet has a client of its own.
            let routes = match proxy::routes(url.as_url()).await {
                Ok(routes) => routes,
                Err(reason) => return Response::network_error(NetworkError::HttpError(reason)),
            };
            let response_future = obtain_response(
                fetch_params,
                (
                    &context.state.client,
                    &routes,
                    proxy::authorization(url.as_url(), &routes),
                ),
                &url,
                body,
                Some(&request_id),
                context,
                fetch_terminated_sender,
            );

            // This will only get the headers, the body is read later
            // Sanderling: nobody waits for a server any more once the request is cancelled. That closes
            // the connection.
            let answer = tokio::select! {
                biased;
                () = context.cancellation_listener.wait() => {
                    return Response::network_error(NetworkError::LoadCancelled);
                },
                answer = response_future => answer,
            };
            let (response_stream, msg) = match answer {
                Ok((stream, _))
                    if stream.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED &&
                        let Some(server) = stream.extensions().get::<Server>().cloned() =>
                {
                    let words = stream.headers().get_all(header::PROXY_AUTHENTICATE);
                    let words: Vec<_> = (words.iter())
                        .filter_map(|words| words.to_str().ok())
                        .collect();
                    let basic = words.iter().find(|words| proxy::takes_basic(words));
                    let words = basic.or(words.first()).copied().unwrap_or_default();
                    return proxy_challenge(&url, &server, words, fetch_params);
                },
                Err(NetworkError::ResourceLoadError(reason))
                    if let Some(reason) = reason.strip_prefix(PROXY_CHALLENGE) &&
                        let Some((server, words)) = reason.split_once('\n') &&
                        let Some(server) = Server::parse(server, proxy::Kind::Http) &&
                        let words = words.to_owned() =>
                {
                    return proxy_challenge(&url, &server, &words, fetch_params);
                },
                Ok(wrapped_response) => wrapped_response,
                // Changed for Sanderling: in place of the certificate, the page gets a secret for
                // allowing it. Others get nothing, and neither does a site that has asked browsers
                // to accept only valid ones.
                Err(NetworkError::SslValidation(reason, certificate)) => {
                    let request = &fetch_params.request;
                    let host = url.host_str().unwrap_or_default();
                    let secret = if request.destination == Destination::Document &&
                        !context.state.hsts_list.read().is_host_secure(host)
                    {
                        context.state.override_manager.refuse(host, certificate)
                    } else {
                        String::new()
                    };
                    return Response::network_error(NetworkError::SslValidation(
                        reason,
                        secret.into_bytes(),
                    ));
                },
                Err(error) => return Response::network_error(error),
            };
            (response_stream, msg)
        },
    };

    let request = &mut fetch_params.request;

    if log_enabled!(log::Level::Info) {
        debug!("{:?} response for {}", response_stream.version(), url);
        for header in response_stream.headers().iter() {
            debug!(" - {:?}", header);
        }
    }

    // Check if there was an error while streaming the request body.
    //
    match fetch_terminated_receiver.recv().await {
        Some(true) => return Response::network_error(NetworkError::ConnectionFailure),
        Some(false) => {},
        _ => warn!("Failed to receive confirmation request was streamed without error."),
    }

    fetch_params
        .timing_info
        .set_attribute(ResourceAttribute::ResponseStart);
    let timing = fetch_params.timing_info.inner().clone();
    let mut response = Response::new(url.clone(), timing);
    response.encoded_size = response_stream.extensions().get::<Meter>().map(Meter::count);

    if let Some(handshake_info) = response_stream.extensions().get::<TlsHandshakeInfo>() {
        let mut hsts_enabled = url
            .host_str()
            .is_some_and(|host| context.state.hsts_list.read().is_host_secure(host));

        if url.scheme() == "https" &&
            let Some(strict_transport_security) = response_stream
                .headers()
                .typed_get::<StrictTransportSecurity>()
        {
            // max-age > 0 enables HSTS, max-age = 0 disables it (RFC 6797 Section 6.1.1)
            hsts_enabled = strict_transport_security.max_age().as_secs() > 0;
        }
        response.tls_security_info = Some(build_tls_security_info(handshake_info, hsts_enabled));
    }

    let status_text = response_stream
        .extensions()
        .get::<ReasonPhrase>()
        .map(ReasonPhrase::as_bytes)
        // Sanderling: newer versions of HTTP have none, and pages get to know that.
        .or_else(|| {
            (response_stream.version() < http::Version::HTTP_2)
                .then(|| response_stream.status().canonical_reason())
                .flatten()
                .map(str::as_bytes)
        })
        .map(Vec::from)
        .unwrap_or_default();
    response.status = HttpStatus::new(response_stream.status(), status_text);

    info!(
        "got {:?} response for {:?}",
        response_stream.status(),
        request.url()
    );
    response.headers = response_stream.headers().clone();
    response.referrer = request.referrer.to_url().cloned();
    response.referrer_policy = request.referrer_policy;

    // Not for sites to say.
    response.headers.remove(EXTENSION_REDIRECT);
    response.headers.remove(PROXY_CHALLENGE);
    if !is_preflight {
        inspector::received(request, response_stream.version(), &response.headers);
        let reply = request_filter::tell(Stage::HeadersReceived, request, |moment| {
            describe(&response, moment)
        })
        .await;
        if let Some(headers) = reply.headers {
            response.headers = headers;
        }
        match reply.action {
            Action::Continue => {},
            Action::Redirect(url) if let Ok(location) = HeaderValue::from_str(url.as_str()) => {
                response.status = HttpStatus::new(
                    StatusCode::TEMPORARY_REDIRECT,
                    b"Internal Redirect".to_vec(),
                );
                if !matches!(url.scheme(), "http" | "https") {
                    response
                        .headers
                        .insert(EXTENSION_REDIRECT, HeaderValue::from_static("1"));
                }
                response.headers.insert(header::LOCATION, location);
                // Other pages must not get this from the cache.
                response
                    .headers
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            },
            _ => return Response::network_error(request_filter::blocked()),
        }
    }

    let response_body = response.body.clone();

    // Sanderling: before `done_chan` is set, or the fetch would wait forever for a body that nobody sends, and keep
    // its connection to a page that is gone.
    let cancellation_listener = context.cancellation_listener.clone();
    if cancellation_listener.cancelled() {
        return Response::network_error(NetworkError::LoadCancelled);
    }

    // We're about to spawn a future to be waited on here
    let (done_sender, done_receiver) = unbounded_channel();
    *done_chan = Some((done_sender.clone(), done_receiver));

    #[cfg(feature = "devtools")]
    let (devtools_request, status, headers, devtools_chan) = {
        if let Some(ref sender) = context.devtools_chan &&
            let Some(msg) = msg
        {
            send_request_to_devtools(msg, sender);
        }
        (
            request.clone(),
            response.status.clone(),
            response.headers.clone(),
            context.devtools_chan.clone(),
        )
    };

    let done_sender2 = done_sender.clone();
    let done_sender3 = done_sender.clone();
    let cancellation_listener2 = cancellation_listener.clone();
    let timing_ptr2 = fetch_params.timing_info.clone();
    let timing_ptr3 = fetch_params.timing_info.clone();
    let url1 = request.url();
    let url2 = url1.clone();

    let prealloc_size: usize = if let Some(possible_length) = response_stream
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|header_value| header_value.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
    {
        // For compressed content, we pre-allocate a multiple of the
        // compressed size, assuming typical content will be highly compressed.
        let multiplier: usize = if response_stream.body().is_encoded() {
            5
        } else {
            1
        };
        possible_length.saturating_mul(multiplier)
    } else {
        // We don't know the length, so we fallback to something to still
        // avoid some reallocs.
        4096
    }
    .min(pref!(network_max_content_length) as usize);
    let _ = done_sender.send(Data::ContentLength(prealloc_size));
    *response_body.lock() = ResponseBody::Receiving(Vec::with_capacity(prealloc_size));
    let response_body2 = response_body.clone();
    let cancellation_listener3 = cancellation_listener.clone();
    let response_body3 = response_body.clone();
    let done_sender4 = done_sender.clone();
    // Sanderling: set before a body that is not whole counts as done, so that the cache never hands it out.
    let aborted = response.aborted.clone();
    let aborted2 = aborted.clone();
    let aborted3 = aborted.clone();
    let makes_do_with_a_part = makes_do_with_a_part(request.destination, &response.headers);

    let reading = response_stream
            .into_body()
            .try_fold(response_body, move |response_body_accumulator, chunk| {
                if cancellation_listener.cancelled() {
                    aborted.store(true, Ordering::Release);
                    *response_body_accumulator.lock() = ResponseBody::Done(vec![]);
                    let _ = done_sender.send(Data::Cancelled);
                    return future::ready(Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Fetch aborted",
                    )));
                }
                if let ResponseBody::Receiving(ref mut body) = *response_body_accumulator.lock() {
                    if cancellation_listener.is_detached() {
                        // A download goes to a file, and can be larger than the memory.
                        *body = Vec::new();
                    } else {
                        body.extend_from_slice(&chunk);
                    }
                    let _ = done_sender.send(Data::Payload(chunk));
                }
                future::ready(Ok(response_body_accumulator))
            })
            .and_then(move |complete_response_body| {
                debug!("successfully finished response for {:?}", url1);
                let mut body = complete_response_body.lock();
                let mut completed_body = match *body {
                    ResponseBody::Receiving(ref mut body) => std::mem::take(body),
                    _ => vec![],
                };
                // This allocation may be retained by the http-cache.
                completed_body.shrink_to_fit();
                // If devtools is disabled avoid cloning, since the result would
                // be unused anyway.
                #[cfg(feature = "devtools")]
                let devtools_response_body = if devtools_chan.is_some() {
                    let (data, truncated, content_size) = body_for_devtools(&completed_body);
                    Some(DevtoolsHttpResponseBody {
                        data: data.into(),
                        truncated,
                        content_size,
                    })
                } else {
                    None
                };
                *body = ResponseBody::Done(completed_body);
                #[cfg(feature = "devtools")]
                send_response_values_to_devtools(
                    Some(headers),
                    status,
                    devtools_response_body,
                    CacheState::None,
                    &devtools_request,
                    devtools_chan,
                );
                timing_ptr2.set_attribute(ResourceAttribute::ResponseEnd);
                let _ = done_sender2.send(Data::Done);
                future::ready(Ok(()))
            })
            .map_err(move |error| {
                aborted2.store(true, Ordering::Release);
                if let std::io::ErrorKind::InvalidData = error.kind() {
                    debug!("Content decompression error for {:?}", url2);
                    let _ = done_sender3.send(Data::Error(NetworkError::DecompressionError));
                    let mut body = response_body2.lock();

                    *body = ResponseBody::Done(vec![]);
                }
                if cancellation_listener2.is_detached() || !makes_do_with_a_part {
                    // Half a file or half a script is of no use.
                    let error = NetworkError::ResourceLoadError(error.to_string());
                    let _ = done_sender3.send(Data::Error(error));
                }
                debug!("finished response for {:?}", url2);
                let mut body = response_body2.lock();
                let completed_body = match *body {
                    ResponseBody::Receiving(ref mut body) => std::mem::take(body),
                    _ => vec![],
                };
                *body = ResponseBody::Done(completed_body);
                timing_ptr3.set_attribute(ResourceAttribute::ResponseEnd);
                let _ = done_sender3.send(Data::Done);
            });
    // Sanderling: a server that sends nothing for a while must not keep the connection either.
    spawn_task(async move {
        tokio::select! {
            biased;
            _ = reading => {},
            () = cancellation_listener3.wait() => {
                aborted3.store(true, Ordering::Release);
                *response_body3.lock() = ResponseBody::Done(vec![]);
                let _ = done_sender4.send(Data::Cancelled);
            },
        }
    });

    // TODO these substeps aren't possible yet
    // Substep 1

    // Substep 2

    // TODO Read request

    // Step 6-11
    // (needs stream bodies)

    // Step 13
    // TODO this step isn't possible yet (CSP)

    // Step 14, update the cached response, done via the shared response body.

    // TODO this step isn't possible yet
    // Step 15
    // Changed for Sanderling: a page that nobody has opened yet keeps its cookies for itself and
    // clears nothing.
    let prepared = prepared::of(request.target_webview_id);
    if credentials_flag {
        let store = |cookie, url: &ServoUrl, source| match &prepared {
            Some(page) => page.set_cookie(&context.state, cookie, url, source),
            None => context.state.cookie_jar.write().push(cookie, url, source),
        };
        let cookie_context = CookieContext::for_request(request);
        set_cookies_from_headers(&url, &response.headers, store, &cookie_context);
    }
    if prepared.is_none() {
        context
            .state
            .hsts_list
            .write()
            .update_hsts_list_from_response(&url, &response.headers);
        clear_site_data(&url, &response.headers, &context.state.cookie_jar);
    }
    if prepared.is_none() && url.is_potentially_trustworthy() {
        let directives = parse_clear_site_data(&response.headers);
        if directives.cache {
            context.state.http_cache.clear_for_origin(&url).await;
        }
        if (directives.cache || directives.storage) && !context.state.is_private {
            let message = NetToEmbedderMsg::ForgetCompiledScripts(url.clone());
            context.state.embedder_proxy.send(message);
        }
        if directives.storage {
            // The embedder derives the site from this net-authenticated URL and clears the
            // site's web/session/IndexedDB/Cache storage; the page cannot name another site.
            let (done, is_done) = tokio::sync::oneshot::channel();
            context
                .state
                .embedder_proxy
                .send(NetToEmbedderMsg::ClearStorageForOrigin(
                    url.clone(),
                    context.state.is_private,
                    done,
                ));
            // The page of this response must not find what was there. A browser that is busy for
            // very long does not stop the page for good.
            let _ = timeout(LONGEST_WAIT_FOR_CLEARING, is_done).await;
        }
    }

    // TODO these steps
    // Step 16
    // Substep 1
    // Substep 2
    // Sub-substep 1
    // Sub-substep 2
    // Sub-substep 3
    // Sub-substep 4
    // Substep 3

    // Step 16

    // Ensure we don't override "responseEnd" on successful return of this function
    response_end_timer.neuter();
    response
}

/// [CORS preflight fetch](https://fetch.spec.whatwg.org#cors-preflight-fetch)
async fn cors_preflight_fetch(request: &Request, context: &FetchContext) -> Response {
    // Step 1. Let preflight be a new request whose method is `OPTIONS`, URL list is a clone
    // of request’s URL list, initiator is request’s initiator, destination is request’s destination,
    // origin is request’s origin, referrer is request’s referrer, referrer policy is request’s
    // referrer policy, mode is "cors", and response tainting is "cors".
    let mut preflight = RequestBuilder::new(
        request.target_webview_id,
        request.current_url_with_blob_claim(),
        request.referrer.clone(),
    )
    .method(Method::OPTIONS)
    .origin(match &request.origin {
        Origin::Client => {
            unreachable!("We shouldn't get Client origin in cors_preflight_fetch.")
        },
        Origin::Origin(origin) => origin.clone(),
    })
    .pipeline_id(request.pipeline_id)
    .initiator(request.initiator)
    .destination(request.destination)
    .referrer_policy(request.referrer_policy)
    .mode(RequestMode::CorsMode)
    .response_tainting(ResponseTainting::CorsTainting)
    .policy_container(match &request.policy_container {
        RequestPolicyContainer::Client => {
            unreachable!("We should have a policy container for request in cors_preflight_fetch")
        },
        RequestPolicyContainer::PolicyContainer(policy_container) => policy_container.clone(),
    })
    .url_list(request.url_list.clone())
    .build();

    // Step 2. Append (`Accept`, `*/*`) to preflight’s header list.
    preflight
        .headers
        .insert(ACCEPT, HeaderValue::from_static("*/*"));

    // Step 3. Append (`Access-Control-Request-Method`, request’s method) to preflight’s header list.
    preflight
        .headers
        .typed_insert::<AccessControlRequestMethod>(AccessControlRequestMethod::from(
            request.method.clone(),
        ));

    // Step 4. Let headers be the CORS-unsafe request-header names with request’s header list.
    let headers = get_cors_unsafe_header_names(&request.headers);

    // Step 5 If headers is not empty, then:
    if !headers.is_empty() {
        // 5.1 Let value be the items in headers separated from each other by `,`
        // TODO(36451): replace this with typed_insert when headers fixes headers#207
        preflight.headers.insert(
            ACCESS_CONTROL_REQUEST_HEADERS,
            HeaderValue::from_bytes(itertools::join(headers.iter(), ",").as_bytes())
                .unwrap_or(HeaderValue::from_static("")),
        );
    }

    // Step 6. Let response be the result of running HTTP-network-or-cache fetch given a
    // new fetch params whose request is preflight.
    let mut fetch_params = FetchParams::new(
        preflight.clone(),
        ResourceFetchTiming::new(ResourceTimingType::None).into(),
    );

    send_early_httprequest_to_devtools(&preflight, context);

    let response =
        http_network_or_cache_fetch(&mut fetch_params, false, false, &mut None, context).await;

    send_response_to_devtools(&preflight, context, &response, None);
    send_security_info_to_devtools(&preflight, context, &response);

    // Step 7. If a CORS check for request and response returns success and response’s status is an ok status, then:
    if cors_check(request, &response).is_ok() && response.status.code().is_success() {
        // Step 7.1 Let methods be the result of extracting header list values given
        // `Access-Control-Allow-Methods` and response’s header list.
        let mut methods = if response
            .headers
            .contains_key(header::ACCESS_CONTROL_ALLOW_METHODS)
        {
            match response.headers.typed_get::<AccessControlAllowMethods>() {
                Some(methods) => methods.iter().collect(),
                // Step 7.3 If either methods or headerNames is failure, return a network error.
                None => {
                    return Response::network_error(NetworkError::CorsAllowMethods);
                },
            }
        } else {
            vec![]
        };

        // Step 7.2 Let headerNames be the result of extracting header list values given
        // `Access-Control-Allow-Headers` and response’s header list.
        let header_names = if response
            .headers
            .contains_key(header::ACCESS_CONTROL_ALLOW_HEADERS)
        {
            match response.headers.typed_get::<AccessControlAllowHeaders>() {
                Some(names) => names.iter().collect(),
                // Step 7.3 If either methods or headerNames is failure, return a network error.
                None => {
                    return Response::network_error(NetworkError::CorsAllowHeaders);
                },
            }
        } else {
            vec![]
        };

        debug!(
            "CORS check: Allowed methods: {:?}, current method: {:?}",
            methods, request.method
        );

        // Step 7.4 If methods is null and request’s use-CORS-preflight flag is set,
        // then set methods to a new list containing request’s method.
        if methods.is_empty() && request.use_cors_preflight {
            methods = vec![request.method.clone()];
        }

        // Step 7.5 If request’s method is not in methods, request’s method is not a CORS-safelisted method,
        // and request’s credentials mode is "include" or methods does not contain `*`, then return a network error.
        if methods
            .iter()
            .all(|method| *method.as_str() != *request.method.as_ref()) &&
            !is_cors_safelisted_method(&request.method) &&
            (request.credentials_mode == CredentialsMode::Include ||
                methods.iter().all(|method| method.as_ref() != "*"))
        {
            return Response::network_error(NetworkError::CorsMethod);
        }

        debug!(
            "CORS check: Allowed headers: {:?}, current headers: {:?}",
            header_names, request.headers
        );

        // Step 7.6 If one of request’s header list’s names is a CORS non-wildcard request-header name
        // and is not a byte-case-insensitive match for an item in headerNames, then return a network error.
        //
        // Note: This check deviates from the spec. Other browsers (Chrome, Firefox, Safari) all treat a
        // `*` in headerNames as covering CORS non-wildcard request-header names.
        let header_names_set: HashSet<&HeaderName> = HashSet::from_iter(header_names.iter());
        if request.headers.iter().any(|(name, _)| {
            is_cors_non_wildcard_request_header_name(name) &&
                !header_names_set.contains(name) &&
                !header_names_set.contains(&HeaderName::from_static("*"))
        }) {
            return Response::network_error(NetworkError::CorsAuthorization);
        }

        // Step 7.7 For each unsafeName of the CORS-unsafe request-header names with request’s header list,
        // if unsafeName is not a byte-case-insensitive match for an item in headerNames and request’s credentials
        // mode is "include" or headerNames does not contain `*`, return a network error.
        let unsafe_names = get_cors_unsafe_header_names(&request.headers);
        for unsafe_name in unsafe_names.iter() {
            if !header_names_set.contains(unsafe_name) &&
                (request.credentials_mode == CredentialsMode::Include ||
                    !header_names_set.contains(&HeaderName::from_static("*")))
            {
                return Response::network_error(NetworkError::CorsHeaders);
            }
        }

        // Step 7.8 Let max-age be the result of extracting header list values given
        // `Access-Control-Max-Age` and response’s header list.
        let max_age: Option<Duration> = response
            .headers
            .typed_get::<AccessControlMaxAge>()
            .map(|acma| acma.into());

        // Step 7.9 If max-age is failure or null, then set max-age to 5.
        let max_age = max_age.unwrap_or(Duration::from_secs(5));

        // Step 7.10 If max-age is greater than an imposed limit on max-age, then set max-age to the imposed limit.
        // TODO: Need to define what an imposed limit on max-age is

        // Step 7.11 If the user agent does not provide for a cache, then return response.
        // NOTE: This can be ignored, we do have a CORS cache

        {
            let mut cors_cache = context.state.cors_cache.write();
            // Step 7.12 For each method in methods for which there is a method cache entry match using request,
            // set matching entry’s max-age to max-age.
            // Step 7.13 For each method in methods for which there is no method cache entry match using request,
            // create a new cache entry with request, max-age, method, and null.
            for method in &methods {
                cors_cache.match_method_and_update(request, method, max_age);
            }

            // Step 7.14 For each headerName in headerNames for which there is a header-name cache entry match using request,
            // set matching entry’s max-age to max-age.
            // Step 7.15 For each headerName in headerNames for which there is no header-name cache entry match using request,
            // create a new cache entry with request, max-age, null, and headerName.
            for header_name in &header_names {
                cors_cache.match_header_and_update(request, header_name, max_age);
            }
        }

        // Step 7.16 Return response.
        return response;
    }

    // Step 8 Return a network error.
    Response::network_error(NetworkError::CorsGeneral)
}

/// [CORS check](https://fetch.spec.whatwg.org#concept-cors-check)
fn cors_check(request: &Request, response: &Response) -> Result<(), ()> {
    // Step 1. Let origin be the result of getting `Access-Control-Allow-Origin` from response’s header list.
    let Some(origins) =
        get_value_from_header_list(ACCESS_CONTROL_ALLOW_ORIGIN.as_str(), &response.headers)
    else {
        // Step 2. If origin is null, then return failure.
        return Err(());
    };
    let origin = String::from_utf8(origins).map_err(|_| ())?;

    // Step 3. If request’s credentials mode is not "include" and origin is `*`, then return success.
    if request.credentials_mode != CredentialsMode::Include && origin == "*" {
        return Ok(());
    }

    // Step 4. If the result of byte-serializing a request origin with request is not origin, then return failure.
    if serialize_request_origin(request).to_string() != origin {
        return Err(());
    }

    // Step 5. If request’s credentials mode is not "include", then return success.
    if request.credentials_mode != CredentialsMode::Include {
        return Ok(());
    }

    // Step 6. Let credentials be the result of getting `Access-Control-Allow-Credentials` from response’s header list.
    let credentials = response
        .headers
        .typed_get::<AccessControlAllowCredentials>();

    // Step 7. If credentials is `true`, then return success.
    if credentials.is_some() {
        return Ok(());
    }

    // Step 8. Return failure.
    Err(())
}

fn has_credentials(url: &ServoUrl) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn is_no_store_cache(headers: &HeaderMap) -> bool {
    headers.contains_key(header::IF_MODIFIED_SINCE) |
        headers.contains_key(header::IF_NONE_MATCH) |
        headers.contains_key(header::IF_UNMODIFIED_SINCE) |
        headers.contains_key(header::IF_MATCH) |
        headers.contains_key(header::IF_RANGE)
}

/// <https://fetch.spec.whatwg.org/#redirect-status>
pub(crate) fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY |
            StatusCode::FOUND |
            StatusCode::SEE_OTHER |
            StatusCode::TEMPORARY_REDIRECT |
            StatusCode::PERMANENT_REDIRECT
    )
}

/// <https://fetch.spec.whatwg.org/#serializing-a-request-origin>
fn serialize_request_origin(request: &Request) -> headers::Origin {
    // Step 1. Assert: request’s origin is not "client".
    let Origin::Origin(origin) = &request.origin else {
        panic!("origin cannot be \"client\" at this point in time");
    };

    // Step 2. If request’s redirect-taint is not "same-origin", then return "null".
    if request.redirect_taint_for_request() != RedirectTaint::SameOrigin {
        return headers::Origin::NULL;
    }

    // Step 3. Return request’s origin, serialized.
    serialize_origin(origin)
}

/// Step 3 of <https://fetch.spec.whatwg.org/#serializing-a-request-origin>.
pub fn serialize_origin(origin: &ImmutableOrigin) -> headers::Origin {
    match origin {
        ImmutableOrigin::Opaque(_) => headers::Origin::NULL,
        ImmutableOrigin::Tuple(scheme, host, port) => {
            // Note: This must be kept in sync with `Origin::ascii_serialization()`, which does not
            // use the port number when a default port is used.
            let port = match (scheme.as_ref(), port) {
                ("http" | "ws", 80) | ("https" | "wss", 443) | ("ftp", 21) => None,
                // Sanderling: extensions have none. Servers look for the address of theirs.
                ("chrome-extension", _) => None,
                _ => Some(*port),
            };

            // TODO: Ensure that hyper/servo don't disagree about valid origin headers
            headers::Origin::try_from_parts(scheme, &host.to_string(), port)
                .unwrap_or(headers::Origin::NULL)
        },
    }
}

/// <https://fetch.spec.whatwg.org/#append-a-request-origin-header>
#[expect(
    clippy::collapsible_match,
    reason = "The current way follows the spec more closely"
)]
pub(crate) fn append_a_request_origin_header(request: &mut Request) {
    // Step 1. Assert: request’s origin is not "client".
    let Origin::Origin(request_origin) = &request.origin else {
        panic!("origin cannot be \"client\" at this point in time");
    };

    // Step 2. Let serializedOrigin be the result of byte-serializing a request origin with request.
    let mut serialized_origin = serialize_request_origin(request);

    // Step 3. If request’s response tainting is "cors" or request’s mode is "websocket",
    //         then append (`Origin`, serializedOrigin) to request’s header list.
    if request.response_tainting == ResponseTainting::CorsTainting ||
        matches!(request.mode, RequestMode::WebSocket { .. })
    {
        request.headers.typed_insert(serialized_origin);
    }
    // Step 4. Otherwise, if request’s method is neither `GET` nor `HEAD`, then:
    else if !matches!(request.method, Method::GET | Method::HEAD) {
        // Step 4.1 If request’s mode is not "cors", then switch on request’s referrer policy:
        if request.mode != RequestMode::CorsMode {
            match request.referrer_policy {
                ReferrerPolicy::NoReferrer => {
                    // Set serializedOrigin to `null`.
                    serialized_origin = headers::Origin::NULL;
                },
                ReferrerPolicy::NoReferrerWhenDowngrade |
                ReferrerPolicy::StrictOrigin |
                ReferrerPolicy::StrictOriginWhenCrossOrigin => {
                    // If request’s origin is a tuple origin, its scheme is "https", and
                    // request’s current URL’s scheme is not "https", then set serializedOrigin to `null`.
                    if let ImmutableOrigin::Tuple(scheme, _, _) = &request_origin &&
                        scheme == "https" &&
                        request.current_url().scheme() != "https"
                    {
                        serialized_origin = headers::Origin::NULL;
                    }
                },
                ReferrerPolicy::SameOrigin => {
                    // If request’s origin is not same origin with request’s current URL’s origin,
                    // then set serializedOrigin to `null`.
                    if *request_origin != request.current_url().origin() {
                        serialized_origin = headers::Origin::NULL;
                    }
                },
                _ => {
                    // Otherwise, do nothing.
                },
            };
        }

        // Step 4.2. Append (`Origin`, serializedOrigin) to request’s header list.
        request.headers.typed_insert(serialized_origin);
        // Sanderling: the one that has opened the page, not the worker.
        if let Some(passed_on) = passed_on(request) &&
            let Some(origin) = &passed_on.origin
        {
            let origin = HeaderValue::from_bytes(origin);
            let origin = origin.unwrap_or(HeaderValue::from_static("null"));
            request.headers.insert(header::ORIGIN, origin);
        }
    }
}

/// Added for Sanderling: what is known of the page whose request a service worker passes on. A page's
/// process could make it up, so it only counts for the server of its own origin.
fn passed_on(request: &Request) -> Option<PassedOn> {
    let is_own = matches!(&request.origin, Origin::Origin(own) if
        request.url_list.iter().all(|url| url.origin() == *own));
    let passed_on = request.passed_on.as_ref()?;
    (is_own && request.mode == RequestMode::SameOrigin).then(|| (**passed_on).clone())
}

/// <https://w3c.github.io/webappsec-fetch-metadata/#abstract-opdef-append-the-fetch-metadata-headers-for-a-request>
fn append_the_fetch_metadata_headers(r: &mut Request) {
    // Step 1. If r’s current url is not an potentially trustworthy URL, return.
    if !r.current_url().is_potentially_trustworthy() {
        return;
    }

    // Step 2. Set the Sec-Fetch-Dest header for r.
    set_the_sec_fetch_dest_header(r);

    // Step 3. Set the Sec-Fetch-Mode header for r.
    set_the_sec_fetch_mode_header(r);

    // Step 4. Set the Sec-Fetch-Site header for r.
    set_the_sec_fetch_site_header(r);

    // Step 5. Set the Sec-Fetch-User header for r.
    set_the_sec_fetch_user_header(r);
}

/// Steps 8.16 to 8.18 in [HTTP network or cache fetch](https://fetch.spec.whatwg.org/#concept-http-network-or-cache-fetch)
fn append_cache_data_to_headers(http_request: &mut Request) {
    match http_request.cache_mode {
        // Step 8.16: If httpRequest’s cache mode is "default" and httpRequest’s header list
        // contains `If-Modified-Since`, `If-None-Match`, `If-Unmodified-Since`, `If-Match`, or
        // `If-Range`, then set httpRequest’s cache mode to "no-store".
        CacheMode::Default if is_no_store_cache(&http_request.headers) => {
            http_request.cache_mode = CacheMode::NoStore;
        },

        // Note that the following steps (8.17 and 8.18) are being considered for removal:
        // https://github.com/whatwg/fetch/issues/722#issuecomment-1420264615

        // Step 8.17: If httpRequest’s cache mode is "no-cache", httpRequest’s prevent no-cache
        // cache-control header modification flag is unset, and httpRequest’s header list does not
        // contain `Cache-Control`, then append (`Cache-Control`, `max-age=0`) to httpRequest’s
        // header list.
        // TODO: Implement request's prevent no-cache cache-control header modification flag
        // https://fetch.spec.whatwg.org/#no-cache-prevent-cache-control
        CacheMode::NoCache if !http_request.headers.contains_key(header::CACHE_CONTROL) => {
            http_request
                .headers
                .typed_insert(CacheControl::new().with_max_age(Duration::from_secs(0)));
        },

        // Step 8.18: If httpRequest’s cache mode is "no-store" or "reload", then:
        CacheMode::Reload | CacheMode::NoStore => {
            // Step 8.18.1: If httpRequest’s header list does not contain `Pragma`, then append
            // (`Pragma`, `no-cache`) to httpRequest’s header list.
            if !http_request.headers.contains_key(header::PRAGMA) {
                http_request.headers.typed_insert(Pragma::no_cache());
            }

            // Step 8.18.2: If httpRequest’s header list does not contain `Cache-Control`, then
            // append (`Cache-Control`, `no-cache`) to httpRequest’s header list.
            if !http_request.headers.contains_key(header::CACHE_CONTROL) {
                http_request
                    .headers
                    .typed_insert(CacheControl::new().with_no_cache());
            }
        },

        _ => {},
    }
}

/// <https://w3c.github.io/webappsec-fetch-metadata/#abstract-opdef-set-dest>
fn set_the_sec_fetch_dest_header(r: &mut Request) {
    // Step 1. Assert: r’s current url is a potentially trustworthy URL.
    debug_assert!(r.current_url().is_potentially_trustworthy());

    // Step 2. Let header be a Structured Header whose value is a token.
    // Step 3. If r’s destination is the empty string, set header’s value to the string "empty".
    // Otherwise, set header’s value to r’s destination.
    let header = r.destination;

    // Step 4. Set a structured field value `Sec-Fetch-Dest`/header in r’s header list.
    r.headers.typed_insert(SecFetchDest(header));
}

/// <https://w3c.github.io/webappsec-fetch-metadata/#abstract-opdef-set-mode>
fn set_the_sec_fetch_mode_header(r: &mut Request) {
    // Step 1. Assert: r’s current url is a potentially trustworthy URL.
    debug_assert!(r.current_url().is_potentially_trustworthy());

    // Step 2. Let header be a Structured Header whose value is a token.
    // Step 3. Set header’s value to r’s mode.
    let header = match passed_on(r) {
        Some(_) => &RequestMode::Navigate,
        None => &r.mode,
    };

    // Step 4. Set a structured field value `Sec-Fetch-Mode`/header in r’s header list.
    r.headers.typed_insert(SecFetchMode::from(header));
}

/// <https://w3c.github.io/webappsec-fetch-metadata/#abstract-opdef-set-site>
pub(crate) fn set_the_sec_fetch_site_header(r: &mut Request) {
    // The webappsec spec seems to have a similar issue as
    // https://github.com/whatwg/fetch/issues/1773
    let Origin::Origin(request_origin) = &r.origin else {
        panic!("request origin cannot be \"client\" at this point")
    };

    // Step 1. Assert: r’s current url is a potentially trustworthy URL.
    debug_assert!(r.current_url().is_potentially_trustworthy());

    // Step 2. Let header be a Structured Header whose value is a token.
    // Step 3. Set header’s value to same-origin.
    let mut header = SecFetchSite::SameOrigin;

    // Step 4. If r is a navigation request that was explicitly caused by a
    // user’s interaction with the user agent, then set header’s value to none.
    // Added for Sanderling: `InProgressLoad::request_builder` notes that in the header itself.
    // Pages cannot set it.
    if r.is_navigation_request() &&
        r.headers
            .get("Sec-Fetch-Site")
            .is_some_and(|value| value == "none")
    {
        header = SecFetchSite::None;
    }

    // Step 5. If header’s value is not none, then for each url in r’s url list:
    if header != SecFetchSite::None {
        for url in &r.url_list {
            // Step 5.1 If url is same origin with r’s origin, continue.
            if url.origin() == *request_origin {
                continue;
            }

            // Step 5.2 Set header’s value to cross-site.
            header = SecFetchSite::CrossSite;

            // Step 5.3 If r’s origin is not same site with url’s origin, then break.
            if !is_same_site(request_origin, &url.origin()) {
                break;
            }

            // Step 5.4 Set header’s value to same-site.
            header = SecFetchSite::SameSite;
        }
    }

    // Step 6. Set a structured field value `Sec-Fetch-Site`/header in r’s header list.
    r.headers.typed_insert(header);
    if let Some(site) = passed_on(r).and_then(|passed_on| passed_on.site) &&
        let Ok(site) = HeaderValue::from_bytes(&site)
    {
        r.headers.insert("sec-fetch-site", site);
    }
}

/// <https://w3c.github.io/webappsec-fetch-metadata/#abstract-opdef-set-user>
fn set_the_sec_fetch_user_header(r: &mut Request) {
    // Step 1. Assert: r’s current url is a potentially trustworthy URL.
    debug_assert!(r.current_url().is_potentially_trustworthy());

    // Step 2. If r is not a navigation request, or if r’s user-activation is false, return.
    if !r.is_navigation_request() || !r.user_activation {
        return;
    }

    // Step 3. Let header be a Structured Header whose value is a token.
    // Step 4. Set header’s value to true.
    let header = SecFetchUser;

    // Step 5. Set a structured field value `Sec-Fetch-User`/header in r’s header list.
    r.headers.typed_insert(header);
}

/// <https://w3c.github.io/webappsec-referrer-policy/#set-requests-referrer-policy-on-redirect>
fn set_requests_referrer_policy_on_redirect(request: &mut Request, response: &Response) {
    // Step 1: Let policy be the result of executing § 8.1 Parse a referrer policy from a
    // Referrer-Policy header on actualResponse.
    let referrer_policy: ReferrerPolicy = response
        .headers
        .typed_get::<headers::ReferrerPolicy>()
        .into();

    // Step 2: If policy is not the empty string, then set request’s referrer policy to policy.
    if referrer_policy != ReferrerPolicy::EmptyString {
        request.referrer_policy = referrer_policy;
    }
}

#[cfg(test)]
mod clear_site_data_tests {
    use http::HeaderValue;
    use net_traits::CookieSource;
    use net_traits::cookie_context::CookieContext;
    use parking_lot::RwLock;
    // For the list of public suffixes.
    use servo_default_resources as _;
    use servo_url::ServoUrl;

    use super::{clear_site_data, parse_clear_site_data};
    use crate::cookie::ServoCookie;
    use crate::cookie_storage::CookieStorage;

    fn jar_with_cookie(url: &ServoUrl) -> RwLock<CookieStorage> {
        let mut storage = CookieStorage::new(5);
        let cookie =
            ServoCookie::from_cookie_string("sid=secret", url, CookieSource::HTTP).unwrap();
        storage.push(cookie, url, CookieSource::HTTP);
        RwLock::new(storage)
    }

    fn cookie_header(jar: &RwLock<CookieStorage>, url: &ServoUrl) -> Option<String> {
        let mut jar = jar.write();
        jar.remove_expired_cookies_for_url(url);
        jar.cookies_for_url(url, CookieSource::HTTP, &CookieContext::unrestricted())
    }

    fn headers_with_clear_site_data(value: &str) -> super::HeaderMap {
        let mut headers = super::HeaderMap::new();
        headers.append("clear-site-data", HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn cookies_are_cleared_over_a_secure_connection() {
        let url = ServoUrl::parse("https://example.org/").unwrap();
        let jar = jar_with_cookie(&url);
        assert_eq!(cookie_header(&jar, &url).as_deref(), Some("sid=secret"));

        clear_site_data(&url, &headers_with_clear_site_data("\"cookies\""), &jar);
        assert_eq!(cookie_header(&jar, &url), None);
    }

    #[test]
    fn the_wildcard_clears_cookies() {
        let url = ServoUrl::parse("https://example.org/").unwrap();
        let jar = jar_with_cookie(&url);
        clear_site_data(&url, &headers_with_clear_site_data("\"*\""), &jar);
        assert_eq!(cookie_header(&jar, &url), None);
    }

    #[test]
    fn cookies_are_not_cleared_over_an_insecure_connection() {
        // A non-loopback http: origin is not potentially trustworthy, so one site cannot clear
        // another's cookies over plain HTTP.
        let url = ServoUrl::parse("http://example.org/").unwrap();
        let jar = jar_with_cookie(&url);
        clear_site_data(&url, &headers_with_clear_site_data("\"cookies\""), &jar);
        assert_eq!(cookie_header(&jar, &url).as_deref(), Some("sid=secret"));
    }

    #[test]
    fn unrelated_directives_leave_cookies_alone() {
        let url = ServoUrl::parse("https://example.org/").unwrap();
        let jar = jar_with_cookie(&url);
        clear_site_data(
            &url,
            &headers_with_clear_site_data("\"storage\", \"cache\""),
            &jar,
        );
        assert_eq!(cookie_header(&jar, &url).as_deref(), Some("sid=secret"));
    }

    #[test]
    fn the_cache_directive_is_parsed() {
        let d = parse_clear_site_data(&headers_with_clear_site_data("\"cache\""));
        assert!(d.cache && !d.cookies);

        let d = parse_clear_site_data(&headers_with_clear_site_data("\"cookies\", \"cache\""));
        assert!(d.cache && d.cookies);

        let wildcard = parse_clear_site_data(&headers_with_clear_site_data("\"*\""));
        assert!(wildcard.cache && wildcard.cookies);

        let storage = parse_clear_site_data(&headers_with_clear_site_data("\"storage\""));
        assert!(storage.storage && !storage.cache && !storage.cookies);

        let wildcard_storage = parse_clear_site_data(&headers_with_clear_site_data("\"*\""));
        assert!(wildcard_storage.storage);

        let unrelated = parse_clear_site_data(&headers_with_clear_site_data("\"executionContexts\""));
        assert!(!unrelated.cache && !unrelated.cookies && !unrelated.storage);
    }
}
