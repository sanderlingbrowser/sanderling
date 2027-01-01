/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A thread that takes a URL and streams back the binary data.

use std::borrow::ToOwned;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::thread;

use cookie::Cookie;
use embedder_traits::GenericEmbedderProxy;
use hyper_serde::Serde;
use log::{debug, trace};
use malloc_size_of_derive::MallocSizeOf;
use net_traits::blob_url_store::{BlobTokenCommunicator, parse_blob_url};
use net_traits::cookie_context::CookieContext;
use net_traits::filemanager_thread::FileTokenCheck;
use net_traits::opener_policy::{self, NewPlace};
use net_traits::page_redirects;
use net_traits::pub_domains::public_suffix_list_size_of;
use net_traits::request::{Destination, PreloadEntry, PreloadId, RequestBuilder, RequestId, RequestMode};
use net_traits::response::{Response, ResponseInit};
use net_traits::{
    AsyncRuntime, CookieData, CookieSource, CoreResourceMsg, CoreResourceThread,
    CustomResponseMediator, DiscardFetch, FetchChannels, FetchTaskTarget, NetworkError,
    ResourceFetchTiming, ResourceThreads, ResourceTimingType, WebSocketDomAction,
    WebSocketNetworkEvent,
};
use parking_lot::{Mutex, RwLock};
use profile_traits::generic_callback::GenericCallback as ProfileGenericCallback;
use profile_traits::mem::{
    ProcessReports, ProfilerChan as MemProfilerChan, Report, ReportKind, ReportsChan,
    perform_memory_report,
};
use profile_traits::path;
use profile_traits::time::ProfilerChan;
use rustc_hash::FxHashMap;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, CallbackSetter, GenericReceiver, GenericReceiverSet, GenericSelectionResult,
    GenericSender,
};
use servo_base::id::WebViewId;
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::Mutex as TokioMutex;

use crate::async_runtime::{init_async_runtime, spawn_task};
use crate::connector::{
    CACertificates, CertificateErrorOverrideManager, create_http_client, create_public_http_client,
    create_tls_config,
};
use crate::cookie::ServoCookie;
use crate::cookie_storage::CookieStorage;
use crate::embedder::NetToEmbedderMsg;
use crate::fetch::cors_cache::CorsCache;
use crate::fetch::fetch_params::{FetchParams, SharedPreloadedResources};
use crate::fetch::methods::{
    AutoRequestBodyStreamCloser, CancellationListener, FetchContext,
    SharedInflightKeepAliveRecords, WebSocketChannel, fetch,
    transfers_request_body_stream_to_later_manual_redirect,
};
use crate::filemanager_thread::FileManager;
use crate::hsts::{self, HstsList};
use crate::http_cache::{
    ForgetEarlyRequest, HttpCache, HttpCacheAssignment, note_early_request, note_guessed_page,
};
use crate::http_loader::{HttpState, http_redirect_fetch};
use crate::link_guesses::{Guess, LinkGuesses};
use crate::page_order::ImportantFile;
use crate::protocols::ProtocolRegistry;
use crate::request_interceptor::RequestInterceptor;
use crate::websocket_loader::create_handshake_request;

/// For each site, and for the frames in the tabs of each other one. The same as in Chromium.
const MAX_COOKIES: usize = 180;

/// Load a file with CA certificate and produce a RootCertStore with the results.
fn load_root_cert_store_from_file(file_path: String) -> io::Result<Vec<CertificateDer<'static>>> {
    let mut pem = BufReader::new(File::open(file_path)?);

    let certs = CertificateDer::pem_reader_iter(&mut pem)
        .filter_map(|cert| {
            cert.inspect_err(|e| log::error!("Could not load certificate ({e}). Ignoring it."))
                .ok()
        })
        .collect();
    Ok(certs)
}

/// Returns a tuple of (public, private) senders to the new threads.
#[expect(clippy::too_many_arguments)]
pub fn new_resource_threads(
    devtools_sender: Option<crossbeam_channel::Sender<DevtoolsMessage>>,
    time_profiler_chan: ProfilerChan,
    mem_profiler_chan: MemProfilerChan,
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    config_dir: Option<PathBuf>,
    certificate_path: Option<String>,
    ignore_certificate_errors: bool,
    protocols: Arc<ProtocolRegistry>,
) -> (ResourceThreads, ResourceThreads, Box<dyn AsyncRuntime>) {
    // Initialize the async runtime, and get a handle to it for use in clean shutdown.
    let async_runtime = init_async_runtime();

    let ca_certificates = certificate_path
        .and_then(|path| {
            Some(CACertificates::Override(
                load_root_cert_store_from_file(path).ok()?,
            ))
        })
        .unwrap_or_default();

    let (public_core, private_core) = new_core_resource_thread(
        devtools_sender,
        time_profiler_chan,
        mem_profiler_chan,
        embedder_proxy,
        config_dir,
        ca_certificates,
        ignore_certificate_errors,
        protocols,
    );
    (
        ResourceThreads::new(public_core),
        ResourceThreads::new(private_core),
        async_runtime,
    )
}

/// Create a CoreResourceThread
#[expect(clippy::too_many_arguments)]
pub fn new_core_resource_thread(
    devtools_sender: Option<crossbeam_channel::Sender<DevtoolsMessage>>,
    time_profiler_chan: ProfilerChan,
    mem_profiler_chan: MemProfilerChan,
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    config_dir: Option<PathBuf>,
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    protocols: Arc<ProtocolRegistry>,
) -> (CoreResourceThread, CoreResourceThread) {
    let (public_setup_chan, public_setup_port) = generic_channel::channel().unwrap();
    let (private_setup_chan, private_setup_port) = generic_channel::channel().unwrap();
    let (report_chan, report_port) = generic_channel::channel().unwrap();
    let (revoke_sender, revoke_receiver) = generic_channel::channel().unwrap();
    let (refresh_sender, refresh_receiver) = generic_channel::channel().unwrap();

    let blob_token_communicator = Arc::new(Mutex::new(BlobTokenCommunicator {
        revoke_sender,
        refresh_token_sender: refresh_sender,
    }));
    thread::Builder::new()
        .name("ResourceManager".to_owned())
        .spawn(move || {
            let resource_manager = CoreResourceManager::new(
                devtools_sender,
                time_profiler_chan,
                embedder_proxy.clone(),
                ca_certificates.clone(),
                ignore_certificate_errors,
                blob_token_communicator,
            );

            let mut channel_manager = ResourceChannelManager {
                resource_manager,
                config_dir,
                ca_certificates,
                ignore_certificate_errors,
                cancellation_listeners: Default::default(),
                link_guesses: None,
                early_pages: Vec::new(),
            };

            mem_profiler_chan.run_with_memory_reporting(
                || {
                    channel_manager.start(
                        public_setup_port,
                        private_setup_port,
                        report_port,
                        revoke_receiver,
                        refresh_receiver,
                        protocols,
                        embedder_proxy,
                    )
                },
                String::from("network-cache-reporter"),
                report_chan,
                CoreResourceMsg::CollectMemoryReport,
            );
        })
        .expect("Thread spawning failed");
    (public_setup_chan, private_setup_chan)
}

type SharedGuesses = Arc<Mutex<LinkGuesses>>;

struct ResourceChannelManager {
    resource_manager: CoreResourceManager,
    config_dir: Option<PathBuf>,
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    cancellation_listeners: FxHashMap<RequestId, Weak<CancellationListener>>,
    /// Added for Sanderling, with the state of all but private windows.
    link_guesses: Option<(SharedGuesses, Arc<HttpState>)>,
    /// Added for Sanderling: the requests for pages behind links that nobody had opened yet, with the
    /// tab.
    early_pages: Vec<(WebViewId, ServoUrl, Weak<CancellationListener>)>,
}

/// Sanderling: creates the public `HttpState` and loads link guesses. `create_public_http_client`
/// publishes the client to `preconnect` immediately so queued early preconnects run in parallel
/// with `DiskCache`, `saved_cookies`, `HstsList`, and `LinkGuesses`. The private `HttpState` is
/// created lazily on the first private-channel message.
fn create_public_http_state(
    config_dir: Option<&Path>,
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
) -> (Arc<HttpState>, Option<LinkGuesses>) {
    // Changed for Sanderling: passwords for HTTP sign-in are not kept on disk, as in Chrome.
    let auth_cache = AuthCache::default();
    let override_manager = CertificateErrorOverrideManager::new();

    // Sanderling: overlap DiskCache open, cookie jar decrypt/parse, HSTS + LinkGuesses load,
    // and public TLS/client initialization (which drains queued preconnects via `make_public`
    // immediately without waiting for disk/cookie loading or an unused private client).
    let ((hsts_list, link_guesses), cookie_jar, public_http_cache, public_client) =
        thread::scope(|scope| {
            let cookies_handle = scope.spawn(|| {
                config_dir
                    .and_then(crate::saved_cookies::load)
                    .unwrap_or_else(|| CookieStorage::new(MAX_COOKIES))
                    .watched()
            });
            let disk_cache_handle = scope.spawn(|| HttpCache::new(HttpCacheAssignment::Public));
            let small_files_handle = scope.spawn(|| {
                let hsts = config_dir
                    .and_then(|config_dir| {
                        servo_base::read_json_from_file(config_dir, "hsts_list.json").ok()
                    })
                    .unwrap_or_default();
                let guesses = LinkGuesses::load(config_dir);
                (hsts, guesses)
            });
            let public_client = create_public_http_client(create_tls_config(
                ca_certificates,
                ignore_certificate_errors,
                override_manager.clone(),
            ));
            (
                small_files_handle
                    .join()
                    .unwrap_or_else(|_| (HstsList::default(), None)),
                cookies_handle
                    .join()
                    .unwrap_or_else(|_| CookieStorage::new(MAX_COOKIES).watched()),
                disk_cache_handle
                    .join()
                    .unwrap_or_else(|_| HttpCache::new(HttpCacheAssignment::Public)),
                public_client,
            )
        });

    let http_state = HttpState {
        hsts_list: RwLock::new(hsts_list),
        cookie_jar: RwLock::new(cookie_jar),
        auth_cache: RwLock::new(auth_cache),
        cors_cache: RwLock::new(CorsCache::default()),
        history_states: RwLock::new(FxHashMap::default()),
        http_cache: public_http_cache,
        client: public_client,
        override_manager,
        embedder_proxy,
        is_private: false,
    };

    let http_state = Arc::new(http_state);
    crate::cookie_access::use_state(&http_state);
    (http_state, link_guesses)
}

/// Sanderling: created lazily on first private-channel message so public window startup never
/// pays to build a second TLS config / HTTP client.
fn create_private_http_state(
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
) -> Arc<HttpState> {
    let private_override_manager = CertificateErrorOverrideManager::new();
    let private_client = create_http_client(create_tls_config(
        ca_certificates,
        ignore_certificate_errors,
        private_override_manager.clone(),
    ));
    Arc::new(HttpState {
        hsts_list: RwLock::new(HstsList::default()),
        cookie_jar: RwLock::new(CookieStorage::new(MAX_COOKIES)),
        auth_cache: RwLock::new(AuthCache::default()),
        cors_cache: RwLock::new(CorsCache::default()),
        history_states: RwLock::new(FxHashMap::default()),
        http_cache: HttpCache::new(HttpCacheAssignment::Private),
        client: private_client,
        override_manager: private_override_manager,
        embedder_proxy,
        is_private: true,
    })
}

impl ResourceChannelManager {
    #[expect(clippy::too_many_arguments)]
    fn start(
        &mut self,
        public_receiver: GenericReceiver<CoreResourceMsg>,
        private_receiver: GenericReceiver<CoreResourceMsg>,
        memory_reporter: GenericReceiver<CoreResourceMsg>,
        revoke_receiver: GenericReceiver<CoreResourceMsg>,
        refresh_receiver: GenericReceiver<CoreResourceMsg>,
        protocols: Arc<ProtocolRegistry>,
        embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    ) {
        let (public_http_state, link_guesses) = create_public_http_state(
            self.config_dir.as_deref(),
            self.ca_certificates.clone(),
            self.ignore_certificate_errors,
            embedder_proxy.clone(),
        );
        let mut private_http_state: Option<Arc<HttpState>> = None;
        let _saved_cookies_guard = self.config_dir.as_ref().map(|folder| {
            crate::saved_cookies::keep_saved(Arc::downgrade(&public_http_state), folder.clone())
        });

        self.link_guesses = link_guesses
            .map(|guesses| (Arc::new(Mutex::new(guesses)), public_http_state.clone()));

        let mut rx_set = GenericReceiverSet::new();
        let private_id = rx_set.add(private_receiver);
        let public_id = rx_set.add(public_receiver);
        let reporter_id = rx_set.add(memory_reporter);
        let revoker_id = rx_set.add(revoke_receiver);
        let refresh_id = rx_set.add(refresh_receiver);
        let mut selector = rx_set.selector();

        'outer: loop {
            for received in selector.select().into_iter() {
                match received {
                    // Handles case where profiler thread shuts down before resource thread.
                    GenericSelectionResult::ChannelClosed(_) => continue,
                    GenericSelectionResult::Error(error) => {
                        log::error!("Found selection error: {error}")
                    },
                    GenericSelectionResult::AllChannelsClosed(_) => break 'outer,
                    GenericSelectionResult::MessageReceived(id, msg) => {
                        if id == revoker_id {
                            let CoreResourceMsg::RevokeTokenForFile(revocation_request) = msg
                            else {
                                log::error!("Blob revocation channel received unexpected message");
                                continue;
                            };
                            self.resource_manager.filemanager.invalidate_token(
                                &FileTokenCheck::Required(revocation_request.token),
                                &revocation_request.blob_id,
                            )
                        } else if id == refresh_id {
                            let CoreResourceMsg::RefreshTokenForFile(refresh_request) = msg else {
                                log::error!("Blob revocation channel received unexpected message");
                                continue;
                            };

                            let FileTokenCheck::Required(refreshed_token) = self
                                .resource_manager
                                .filemanager
                                .get_token_for_file(&refresh_request.blob_id, true)
                            else {
                                unreachable!();
                            };
                            let _ = refresh_request.new_token_sender.send(refreshed_token);
                        } else if id == reporter_id {
                            if let CoreResourceMsg::CollectMemoryReport(report_chan) = msg {
                                self.process_report(
                                    report_chan,
                                    &public_http_state,
                                    private_http_state.as_ref(),
                                );
                                continue;
                            } else {
                                log::error!("memory reporter should only send CollectMemoryReport");
                            }
                        } else {
                            let group: &Arc<HttpState> = if id == private_id {
                                &*private_http_state.get_or_insert_with(|| {
                                    create_private_http_state(
                                        self.ca_certificates.clone(),
                                        self.ignore_certificate_errors,
                                        embedder_proxy.clone(),
                                    )
                                })
                            } else {
                                assert_eq!(id, public_id);
                                &public_http_state
                            };
                            if !self.process_msg(msg, group, Arc::clone(&protocols)) {
                                return;
                            }
                        }
                    },
                }
            }
        }
        log::info!("Resource thread terminated");
    }

    fn process_report(
        &mut self,
        msg: ReportsChan,
        public_http_state: &Arc<HttpState>,
        private_http_state: Option<&Arc<HttpState>>,
    ) {
        perform_memory_report(|ops| {
            let mut reports = public_http_state.memory_reports("public", ops);
            if let Some(private_http_state) = private_http_state {
                reports.extend(private_http_state.memory_reports("private", ops));
            }
            reports.extend(vec![
                Report {
                    path: path!["hsts-preload-list"],
                    kind: ReportKind::ExplicitJemallocHeapSize,
                    size: hsts::hsts_preload_size_of(ops),
                },
                Report {
                    path: path!["public-suffix-list"],
                    kind: ReportKind::ExplicitJemallocHeapSize,
                    size: public_suffix_list_size_of(ops),
                },
            ]);
            msg.send(ProcessReports::new(reports));
        })
    }

    fn cancellation_listener(&self, request_id: RequestId) -> Option<Arc<CancellationListener>> {
        self.cancellation_listeners
            .get(&request_id)
            .and_then(Weak::upgrade)
    }

    fn get_or_create_cancellation_listener(
        &mut self,
        request_id: RequestId,
    ) -> Arc<CancellationListener> {
        if let Some(listener) = self.cancellation_listener(request_id) {
            return listener;
        }

        // Clear away any cancellation listeners that are no longer valid.
        self.cancellation_listeners
            .retain(|_, listener| listener.strong_count() > 0);

        let cancellation_listener = Arc::new(Default::default());
        self.cancellation_listeners
            .insert(request_id, Arc::downgrade(&cancellation_listener));
        cancellation_listener
    }

    /// Sanderling: for a request that is made before the user has opened the page.
    fn note_early_page(&mut self, request: &RequestBuilder) -> Arc<CancellationListener> {
        let listener = Arc::default();
        self.early_pages
            .retain(|(_, _, early)| early.strong_count() > 0);
        if request.destination == Destination::Document &&
            let Some(tab) = request.target_webview_id
        {
            let early = (tab, request.url.url(), Arc::downgrade(&listener));
            self.early_pages.push(early);
        }
        listener
    }

    /// Sanderling: the page has been opened, and waits for the answer to its early request.
    fn join_early_page(&mut self, request: &RequestBuilder, listener: &CancellationListener) {
        if request.destination != Destination::Document {
            return;
        }
        let url = request.url.url();
        let early = self.early_pages.iter().rev().find_map(|(tab, address, early)| {
            let is_same = Some(*tab) == request.target_webview_id && *address == url;
            is_same.then(|| early.upgrade()).flatten()
        });
        if let Some(early) = early {
            listener.set_early(early);
        }
    }

    /// Returns false if the thread should exit.
    /// `None` for private windows.
    fn link_guesses(&self, http_state: &Arc<HttpState>) -> Option<SharedGuesses> {
        (self.link_guesses.as_ref())
            .filter(|(_, public)| Arc::ptr_eq(public, http_state))
            .map(|(guesses, _)| guesses.clone())
    }

    fn process_msg(
        &mut self,
        msg: CoreResourceMsg,
        http_state: &Arc<HttpState>,
        protocols: Arc<ProtocolRegistry>,
    ) -> bool {
        match msg {
            CoreResourceMsg::Fetch(request_builder, channels) => match channels {
                FetchChannels::ResponseMsg(sender) => {
                    if request_builder.destination == Destination::Document &&
                        let Some(tab) = request_builder.target_webview_id &&
                        let Some(guesses) = self.link_guesses(http_state)
                    {
                        guesses.lock().open(tab, &request_builder.url.url());
                    }
                    let cancellation_listener =
                        self.get_or_create_cancellation_listener(request_builder.id);
                    // Added for Sanderling: another process has asked for this page already, and
                    // its answer has come.
                    if request_builder.mode == RequestMode::Navigate &&
                        let Some(page) = request_builder.pipeline_id &&
                        opener_policy::is_expected(page) &&
                        opener_policy::take_place(NewPlace {
                            page,
                            request: request_builder.id,
                            target: Box::new(sender.clone()),
                            cancellation: cancellation_listener.clone(),
                        })
                    {
                        return true;
                    }
                    self.join_early_page(&request_builder, &cancellation_listener);
                    self.resource_manager.fetch(
                        request_builder,
                        None,
                        sender,
                        http_state,
                        cancellation_listener,
                        protocols,
                        None,
                    );
                },
                FetchChannels::WebSocket {
                    event_sender,
                    action_receiver,
                } => {
                    let cancellation_listener =
                        self.get_or_create_cancellation_listener(request_builder.id);

                    self.resource_manager.websocket_connect(
                        request_builder,
                        event_sender,
                        action_receiver,
                        http_state,
                        cancellation_listener,
                        protocols,
                    )
                },
                FetchChannels::Hover(since) => {
                    if let Some(tab) = request_builder.target_webview_id &&
                        let Some(guesses) = self.link_guesses(http_state)
                    {
                        let guess = guesses.lock().come(tab, &request_builder.url.url(), since);
                        if let Some(guess) = guess {
                            let early = self.note_early_page(&request_builder);
                            self.resource_manager.fetch(
                                request_builder,
                                None,
                                DiscardFetch,
                                http_state,
                                early,
                                protocols,
                                Some((guesses, guess)),
                            );
                        }
                    }
                },
                FetchChannels::Prefetch
                    if request_builder.destination == Destination::Document &&
                        let Some(tab) = request_builder.target_webview_id &&
                        let Some(guesses) = self.link_guesses(http_state) &&
                        guesses.lock().press(tab, &request_builder.url.url()) => {},
                FetchChannels::Prefetch if !note_early_request(&request_builder) => {},
                FetchChannels::Prefetch => {
                    let early = self.note_early_page(&request_builder);
                    self.resource_manager.fetch(
                        request_builder,
                        None,
                        DiscardFetch,
                        http_state,
                        early,
                        protocols,
                        None,
                    )
                },
                FetchChannels::Preconnect => {
                    // Sanderling: warm up DNS/TCP/TLS for `<link rel="preconnect">` in public
                    // windows; private windows stay isolated from the global public pool.
                    if !http_state.is_private {
                        let url = request_builder.url.url();
                        if matches!(url.scheme(), "http" | "https") {
                            crate::preconnect::preconnect(url.as_url());
                        }
                    }
                },
            },
            CoreResourceMsg::LeaveLink(tab, time) => {
                if let Some(guesses) = self.link_guesses(http_state) {
                    guesses.lock().leave(tab, time);
                }
            },
            CoreResourceMsg::Cancel(request_ids) => {
                for cancellation_listener in request_ids
                    .into_iter()
                    .filter_map(|request_id| self.cancellation_listener(request_id))
                {
                    cancellation_listener.cancel();
                }
            },
            CoreResourceMsg::DeleteCookiesForSites(sites, sender) => {
                http_state
                    .cookie_jar
                    .write()
                    .delete_cookies_for_sites(&sites);
                let _ = sender.send(());
            },
            CoreResourceMsg::Forget(sites, sender) => {
                http_state.cookie_jar.write().forget(&sites);
                http_state
                    .auth_cache
                    .write()
                    .entries
                    .retain(|origin, _| !sites.contain(origin));
                // They must not come back if the browser does not close properly.
                if let Some(config_dir) = &self.config_dir {
                    crate::saved_cookies::save(&http_state.cookie_jar, config_dir);
                }
                let _ = sender.send(());
            },
            CoreResourceMsg::DeleteSessionCookies(sender) => {
                http_state.cookie_jar.write().clear_session_cookies();
                let _ = sender.send(());
            },
            CoreResourceMsg::DeleteCookies(request, sender) => {
                http_state
                    .cookie_jar
                    .write()
                    .clear_storage(request.as_ref());
                if let Some(sender) = sender {
                    let _ = sender.send(());
                }
                return true;
            },
            CoreResourceMsg::DeleteCookie(request, name) => {
                http_state
                    .cookie_jar
                    .write()
                    .delete_cookie_with_name(&request, name);
                return true;
            },
            CoreResourceMsg::FetchRedirect(request_builder, res_init, sender) => {
                let cancellation_listener =
                    self.get_or_create_cancellation_listener(request_builder.id);
                self.resource_manager.fetch(
                    request_builder,
                    Some(res_init),
                    sender,
                    http_state,
                    cancellation_listener,
                    protocols,
                    None,
                )
            },
            CoreResourceMsg::SetCookieForUrl(request, cookie, source, sender) => {
                self.resource_manager.set_cookie_for_url(
                    &request,
                    cookie.into_inner().to_owned(),
                    source,
                    &CookieContext::unrestricted(),
                    http_state,
                );
                if let Some(sender) = sender {
                    let _ = sender.send(());
                }
            },
            CoreResourceMsg::SetCookiesForUrl(request, cookies, source, place) => {
                let context = CookieContext::for_place(&place, &request);
                for cookie in cookies {
                    self.resource_manager.set_cookie_for_url(
                        &request,
                        cookie.into_inner(),
                        source,
                        &context,
                        http_state,
                    );
                }
            },
            CoreResourceMsg::SetCookieForUrlAsync(cookie_store_id, url, cookie, source, place) => {
                let context = CookieContext::for_place(&place, &url);
                self.resource_manager.set_cookie_for_url(
                    &url,
                    cookie.into_inner().to_owned(),
                    source,
                    &context,
                    http_state,
                );
                http_state
                    .cookie_jar
                    .read()
                    .send_response(cookie_store_id, CookieData::Set(Ok(())));
            },
            CoreResourceMsg::GetCookieStringForUrl(url, consumer, source, place) => {
                let context = CookieContext::for_place(&place, &url);
                // Sanderling: shared-read fast path avoids serializing against HTTP requests.
                let cookies = {
                    let cookie_jar = http_state.cookie_jar.read();
                    cookie_jar.cookies_for_url_readonly(&url, source, &context)
                };
                let cookies = match cookies {
                    Some(cookies) => cookies,
                    None => {
                        let mut cookie_jar = http_state.cookie_jar.write();
                        cookie_jar.remove_expired_cookies_for_url(&url);
                        cookie_jar.cookies_for_url(&url, source, &context)
                    },
                };
                consumer.send_or_ignore(cookies);
            },
            CoreResourceMsg::GetCookiesForUrl(url, consumer, source) => {
                let cookies = {
                    let cookie_jar = http_state.cookie_jar.read();
                    cookie_jar.cookies_data_for_url_readonly(
                        &url,
                        source,
                        &CookieContext::unrestricted(),
                    )
                };
                let cookies = match cookies {
                    Some(cookies) => cookies.into_iter().map(Serde).collect(),
                    None => {
                        let mut cookie_jar = http_state.cookie_jar.write();
                        cookie_jar.remove_expired_cookies_for_url(&url);
                        cookie_jar
                            .cookies_data_for_url(&url, source, &CookieContext::unrestricted())
                            .map(Serde)
                            .collect()
                    },
                };
                consumer.send_or_ignore(cookies);
            },
            CoreResourceMsg::GetCookieDataForUrlAsync(cookie_store_id, url, name, place) => {
                let context = CookieContext::for_place(&place, &url);
                let fast = {
                    let cookie_jar = http_state.cookie_jar.read();
                    cookie_jar
                        .query_cookies_readonly(&url, name.as_deref(), &context)
                        .map(|cookies| {
                            let cookie = cookies.into_iter().map(Serde).next();
                            cookie_jar.send_response(cookie_store_id, CookieData::Get(cookie));
                        })
                };
                if fast.is_none() {
                    let mut cookie_jar = http_state.cookie_jar.write();
                    cookie_jar.remove_expired_cookies_for_url(&url);
                    let cookie = cookie_jar
                        .query_cookies(&url, name, &context)
                        .into_iter()
                        .map(Serde)
                        .next();
                    cookie_jar.send_response(cookie_store_id, CookieData::Get(cookie));
                }
            },
            CoreResourceMsg::GetAllCookieDataForUrlAsync(cookie_store_id, url, name, place) => {
                let context = CookieContext::for_place(&place, &url);
                let fast = {
                    let cookie_jar = http_state.cookie_jar.read();
                    cookie_jar
                        .query_cookies_readonly(&url, name.as_deref(), &context)
                        .map(|cookies| {
                            let cookies = cookies.into_iter().map(Serde).collect();
                            cookie_jar.send_response(cookie_store_id, CookieData::GetAll(cookies));
                        })
                };
                if fast.is_none() {
                    let mut cookie_jar = http_state.cookie_jar.write();
                    cookie_jar.remove_expired_cookies_for_url(&url);
                    let cookies = cookie_jar
                        .query_cookies(&url, name, &context)
                        .into_iter()
                        .map(Serde)
                        .collect();
                    cookie_jar.send_response(cookie_store_id, CookieData::GetAll(cookies));
                }
            },
            CoreResourceMsg::EmbedderGetCookiesForUrl(operation_id, url, source) => {
                let cookies = {
                    let cookie_jar = http_state.cookie_jar.read();
                    cookie_jar.cookies_data_for_url_readonly(
                        &url,
                        source,
                        &CookieContext::unrestricted(),
                    )
                };
                let cookies: Vec<Cookie<'static>> = match cookies {
                    Some(cookies) => cookies,
                    None => {
                        let mut cookie_jar = http_state.cookie_jar.write();
                        cookie_jar.remove_expired_cookies_for_url(&url);
                        cookie_jar
                            .cookies_data_for_url(&url, source, &CookieContext::unrestricted())
                            .collect()
                    },
                };
                http_state.embedder_proxy.send(
                    NetToEmbedderMsg::EmbedderCookieOperationResponseWithCookies(
                        operation_id,
                        cookies,
                    ),
                );
            },
            CoreResourceMsg::EmbedderSetCookieForUrl(operation_id, url, cookie, source) => {
                self.resource_manager.set_cookie_for_url(
                    &url,
                    cookie.into_inner(),
                    source,
                    &CookieContext::unrestricted(),
                    http_state,
                );
                http_state
                    .embedder_proxy
                    .send(NetToEmbedderMsg::EmbedderCookieOperationResponse(
                        operation_id,
                    ));
            },
            CoreResourceMsg::EmbedderClearCookies(operation_id) => {
                http_state.cookie_jar.write().clear_storage(None);
                http_state
                    .embedder_proxy
                    .send(NetToEmbedderMsg::EmbedderCookieOperationResponse(
                        operation_id,
                    ));
            },
            CoreResourceMsg::EmbedderClearSessionCookies(operation_id) => {
                http_state.cookie_jar.write().clear_session_cookies();
                http_state
                    .embedder_proxy
                    .send(NetToEmbedderMsg::EmbedderCookieOperationResponse(
                        operation_id,
                    ));
            },
            CoreResourceMsg::NewCookieListener(cookie_store_id, callback, url, place) => {
                http_state
                    .cookie_jar
                    .write()
                    .add_listener(cookie_store_id, url, place, callback);
            },
            CoreResourceMsg::RemoveCookieListener(cookie_store_id) => {
                http_state
                    .cookie_jar
                    .write()
                    .remove_listener(cookie_store_id);
            },
            CoreResourceMsg::NetworkMediator(mediator_chan, origin) => {
                self.resource_manager
                    .sw_managers
                    .insert(origin, mediator_chan);
            },
            CoreResourceMsg::ListCookies(sender) => {
                let mut cookie_jar = http_state.cookie_jar.write();
                cookie_jar.remove_all_expired_cookies();
                sender.send_or_ignore(cookie_jar.cookie_site_descriptors());
            },
            CoreResourceMsg::GetHistoryState(history_state_id, consumer) => {
                let history_states = http_state.history_states.read();
                consumer.send_or_ignore(history_states.get(&history_state_id).cloned());
            },
            CoreResourceMsg::SetHistoryState(history_state_id, structured_data) => {
                let mut history_states = http_state.history_states.write();
                history_states.insert(history_state_id, structured_data);
            },
            CoreResourceMsg::RemoveHistoryStates(states_to_remove) => {
                let mut history_states = http_state.history_states.write();
                for history_state in states_to_remove {
                    history_states.remove(&history_state);
                }
            },
            CoreResourceMsg::GetCacheEntries(sender) => {
                sender.send_or_ignore(http_state.http_cache.cache_entry_descriptors());
            },
            CoreResourceMsg::ClearCache(sender) => {
                http_state.http_cache.clear();
                if let Some(guesses) = self.link_guesses(http_state) {
                    guesses.lock().clear();
                }
                if let Some(sender) = sender {
                    sender.send_or_ignore(());
                }
            },
            CoreResourceMsg::ToFileManager(msg) => self.resource_manager.filemanager.handle(msg),
            CoreResourceMsg::TotalSizeOfInFlightKeepAliveRecords(pipeline_id, sender) => {
                let total = self
                    .resource_manager
                    .in_flight_keep_alive_records
                    .lock()
                    .get(&pipeline_id)
                    .map(|records| {
                        records
                            .iter()
                            .map(|record| record.keep_alive_body_length)
                            .sum()
                    })
                    .unwrap_or_default();
                sender.send_or_ignore(total);
            },
            CoreResourceMsg::Exit(sender) => {
                if let Some(ref config_dir) = self.config_dir {
                    crate::saved_cookies::save(&http_state.cookie_jar, config_dir);
                    let hsts = http_state.hsts_list.read();
                    servo_base::write_json_to_file(&*hsts, config_dir, "hsts_list.json");
                }
                if let Some((guesses, _)) = &self.link_guesses {
                    guesses.lock().save();
                }
                self.resource_manager.exit();

                let _ = sender.send(());
                return false;
            },
            CoreResourceMsg::StoreCacheToDisk(sender) => {
                // Sanderling: cookies too, for when the browser does not close properly.
                if let Some(config_dir) = &self.config_dir {
                    crate::saved_cookies::save(&http_state.cookie_jar, config_dir);
                }
                if let Some(guesses) = self.link_guesses(http_state) {
                    guesses.lock().save();
                }
                let http_state = http_state.clone();
                spawn_task(async move {
                    http_state.http_cache.drain_to_disk().await;
                    let _ = sender.send(());
                })
            },
            // Ignore these messages as they are only sent on very specific channels.
            CoreResourceMsg::CollectMemoryReport(_) |
            CoreResourceMsg::RevokeTokenForFile(..) |
            CoreResourceMsg::RefreshTokenForFile(..) => {},
        }
        true
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct AuthCacheEntry {
    pub user_name: String,
    pub password: String,
}

impl Default for AuthCache {
    fn default() -> Self {
        Self {
            version: 1,
            entries: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct AuthCache {
    pub version: u32,
    pub entries: HashMap<String, AuthCacheEntry>,
}

#[cfg(feature = "devtools")]
type DevtoolsMessage = devtools_traits::DevtoolsControlMsg;

#[cfg(not(feature = "devtools"))]
type DevtoolsMessage = ();

pub struct CoreResourceManager {
    devtools_sender: Option<crossbeam_channel::Sender<DevtoolsMessage>>,
    sw_managers: HashMap<ImmutableOrigin, GenericSender<CustomResponseMediator>>,
    filemanager: FileManager,
    request_interceptor: RequestInterceptor,
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    preloaded_resources: SharedPreloadedResources,
    /// <https://fetch.spec.whatwg.org/#concept-fetch-record>
    in_flight_keep_alive_records: SharedInflightKeepAliveRecords,
}

impl CoreResourceManager {
    pub fn new(
        devtools_sender: Option<crossbeam_channel::Sender<DevtoolsMessage>>,
        _profiler_chan: ProfilerChan,
        embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
        ca_certificates: CACertificates<'static>,
        ignore_certificate_errors: bool,
        blob_token_communicator: Arc<Mutex<BlobTokenCommunicator>>,
    ) -> CoreResourceManager {
        CoreResourceManager {
            devtools_sender,
            sw_managers: Default::default(),
            filemanager: FileManager::new(embedder_proxy.clone(), blob_token_communicator),
            request_interceptor: RequestInterceptor::new(embedder_proxy),
            ca_certificates,
            ignore_certificate_errors,
            preloaded_resources: Default::default(),
            in_flight_keep_alive_records: Default::default(),
        }
    }

    fn handle_preloaded_response(
        preloaded_resources: SharedPreloadedResources,
        preload_id: PreloadId,
        response: Response,
    ) {
        // https://html.spec.whatwg.org/multipage/#preload
        // Step 11.1. If bodyBytes is a byte sequence, then set response's body to bodyBytes as a body.
        // Step 11.2. Otherwise, set response to a network error.
        let response = response
            .get_network_error()
            .map(|_| {
                Response::network_error(NetworkError::ResourceLoadError("Failed to preload".into()))
            })
            .unwrap_or(response);
        let mut preloaded_resources = preloaded_resources.lock().unwrap();
        // Step 11.5. If entry's on response available is null, then set entry's response to response;
        // otherwise call entry's on response available given response.
        if let Some(entry) = preloaded_resources.get_mut(&preload_id) {
            entry.with_response(response);
        }
    }

    /// Exit the core resource manager.
    pub fn exit(&mut self) {
        debug!("Exited CoreResourceManager");
    }

    fn set_cookie_for_url(
        &mut self,
        request: &ServoUrl,
        cookie: Cookie<'static>,
        source: CookieSource,
        context: &CookieContext,
        http_state: &Arc<HttpState>,
    ) {
        if let Some(cookie) = ServoCookie::new_wrapped(cookie, request, source) &&
            let Some(cookie) = cookie.allowed_in(context)
        {
            let mut cookie_jar = http_state.cookie_jar.write();
            cookie_jar.push(cookie, request, source)
        }
    }

    fn fetch<Target: 'static + FetchTaskTarget + Send>(
        &self,
        request_builder: RequestBuilder,
        res_init_: Option<ResponseInit>,
        mut sender: Target,
        http_state: &Arc<HttpState>,
        cancellation_listener: Arc<CancellationListener>,
        protocols: Arc<ProtocolRegistry>,
        guess: Option<(SharedGuesses, Guess)>,
    ) {
        let http_state = http_state.clone();
        #[cfg(feature = "devtools")]
        let devtools_chan = self.devtools_sender.clone();
        let filemanager = self.filemanager.clone();
        let request_interceptor = self.request_interceptor.clone();

        let timing_type = match request_builder.destination {
            Destination::Document => ResourceTimingType::Navigation,
            _ => ResourceTimingType::Resource,
        };

        // Added for Sanderling.
        let important_file = ImportantFile::new(&request_builder);
        let forget_early_request = ForgetEarlyRequest(request_builder.id);

        let guess = guess.map(|guess| (guess, request_builder.clone()));
        let mut request = request_builder.build();
        // Sanderling: a page that was redirected from another process.
        if request.mode == RequestMode::Navigate &&
            let Some(page) = request.pipeline_id
        {
            request.url_list.splice(..0, page_redirects::earlier_urls(page));
            request.redirect_count = request.url_list.len() as u32 - 1;
        }
        let url = request.current_url();

        // In the case of a valid blob URL, acquiring a token granting access to a file,
        // regardless if the URL is revoked after token acquisition.
        //
        // Ideally all callers should have claimed the blob entry themselves, but we're not there
        // yet.
        let (file_token, blob_url_file_id) = match url.scheme() {
            "blob" => {
                if let Some(token) = request.current_url_with_blob_claim().token() {
                    (FileTokenCheck::Required(token.token), Some(token.file_id))
                } else if let Ok(id) = parse_blob_url(&url) {
                    // See https://github.com/servo/servo/issues/25226
                    log::warn!(
                        "Failed to claim blob URL entry of valid blob URL before passing it to `net`. This causes race conditions."
                    );
                    (self.filemanager.get_token_for_file(&id, false), Some(id))
                } else {
                    (FileTokenCheck::ShouldFail, None)
                }
            },
            _ => (FileTokenCheck::NotRequired, None),
        };

        let ca_certificates = self.ca_certificates.clone();
        let ignore_certificate_errors = self.ignore_certificate_errors;
        let in_flight_keep_alive_records = self.in_flight_keep_alive_records.clone();
        let preloaded_resources = self.preloaded_resources.clone();
        if let Some(ref preload_id) = request.preload_id {
            let mut preloaded_resources = self.preloaded_resources.lock().unwrap();
            let entry = PreloadEntry::new(request.integrity_metadata.clone());
            preloaded_resources.insert(preload_id.clone(), entry);
        }

        spawn_task(async move {
            // Images wait until this is done.
            let _important_file = important_file;
            let _forget_early_request = forget_early_request;
            // The page of a link that the mouse has just come to.
            if let Some(((guesses, guess), request)) = guess {
                tokio::time::sleep(guess.wait).await;
                if !guesses.lock().is_still_there(guess) || !note_guessed_page(&request) {
                    return;
                }
            }
            // XXXManishearth: Check origin against pipeline id (also ensure that the mode is allowed)
            // todo load context / mimesniff in fetch
            // todo referrer policy?
            // todo service worker stuff
            let context = FetchContext {
                state: http_state,
                user_agent: servo_config::pref!(user_agent),
                #[cfg(feature = "devtools")]
                devtools_chan,
                filemanager,
                file_token,
                request_interceptor: Arc::new(TokioMutex::new(request_interceptor)),
                cancellation_listener,
                protocols,
                websocket_chan: None,
                ca_certificates,
                ignore_certificate_errors,
                preloaded_resources: preloaded_resources.clone(),
                in_flight_keep_alive_records,
                may_follow: None,
            };

            match res_init_ {
                Some(res_init) => {
                    let response = Response::from_init(res_init, timing_type);

                    let timing = ResourceFetchTiming::new(request.timing_type()).into();
                    let mut fetch_params = FetchParams::new(request, timing);
                    let mut request_body_stream_closer =
                        AutoRequestBodyStreamCloser::new(fetch_params.request.body.as_ref());
                    let response = http_redirect_fetch(
                        &mut fetch_params,
                        response,
                        true,
                        &mut sender,
                        &mut None,
                        &context,
                    )
                    .await;
                    if transfers_request_body_stream_to_later_manual_redirect(
                        &fetch_params.request,
                        &response,
                    ) {
                        request_body_stream_closer.disarm();
                    }
                },
                None => {
                    let preload_id = request.preload_id.clone();
                    let response = fetch(request, &mut sender, &context).await;
                    if let Some(preload_id) = preload_id {
                        Self::handle_preloaded_response(preloaded_resources, preload_id, response);
                    }
                },
            };

            // Remove token after fetch.
            if let Some(id) = blob_url_file_id.as_ref() {
                context
                    .filemanager
                    .invalidate_token(&context.file_token, id);
            }
        });
    }

    /// <https://websockets.spec.whatwg.org/#concept-websocket-establish>
    fn websocket_connect(
        &self,
        mut request: RequestBuilder,
        event_sender: ProfileGenericCallback<WebSocketNetworkEvent>,
        action_receiver: CallbackSetter<WebSocketDomAction>,
        http_state: &Arc<HttpState>,
        cancellation_listener: Arc<CancellationListener>,
        protocols: Arc<ProtocolRegistry>,
    ) {
        let http_state = http_state.clone();
        #[cfg(feature = "devtools")]
        let devtools_chan = self.devtools_sender.clone();
        let filemanager = self.filemanager.clone();
        let request_interceptor = self.request_interceptor.clone();

        let ca_certificates = self.ca_certificates.clone();
        let ignore_certificate_errors = self.ignore_certificate_errors;
        let in_flight_keep_alive_records = self.in_flight_keep_alive_records.clone();
        let preloaded_resources = self.preloaded_resources.clone();

        spawn_task(async move {
            let mut event_sender = event_sender;

            // Let requestURL be a copy of url, with its scheme set to "http", if url’s scheme is
            // "ws"; otherwise to "https"
            let scheme = match request.url.scheme() {
                "ws" => "http",
                _ => "https",
            };
            request
                .url
                .as_mut_url()
                .set_scheme(scheme)
                .unwrap_or_else(|_| panic!("Can't set scheme to {scheme}"));

            match create_handshake_request(request, http_state.clone()) {
                Ok(request) => {
                    let context = FetchContext {
                        state: http_state,
                        user_agent: servo_config::pref!(user_agent),
                        #[cfg(feature = "devtools")]
                        devtools_chan,
                        filemanager,
                        file_token: FileTokenCheck::NotRequired,
                        request_interceptor: Arc::new(TokioMutex::new(request_interceptor)),
                        cancellation_listener,
                        protocols: protocols.clone(),
                        websocket_chan: Some(Arc::new(Mutex::new(WebSocketChannel::new(
                            event_sender.clone(),
                            Some(action_receiver),
                        )))),
                        ca_certificates,
                        ignore_certificate_errors,
                        preloaded_resources,
                        in_flight_keep_alive_records,
                        may_follow: None,
                    };
                    fetch(request, &mut event_sender, &context).await;
                },
                Err(e) => {
                    trace!("unable to create websocket handshake request {:?}", e);
                    let _ = event_sender.send(WebSocketNetworkEvent::Fail);
                },
            }
        });
    }
}
