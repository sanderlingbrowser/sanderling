/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: service workers, as far as requests are concerned.
//!
//! A request of a page that a worker controls goes to that worker first, through the constellation.
//! What the worker answers still passes all checks that an answer from the network would, except
//! for those that need the server's own headers.
//!
//! The scripts of a worker come from what the browser has stored when the worker was installed. A
//! page process never supplies their text.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use content_security_policy::{self as csp, CspList, PolicyDisposition, PolicySource};
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue, LOCATION};
use ipc_channel::ipc::{self, IpcReceiver, IpcSender};
use ipc_channel::router::ROUTER;
use mime::Mime;
use net_traits::cookie_context::{CookieContext, FramePlace, PassedOn};
use net_traits::http_status::HttpStatus;
use net_traits::policy_container::PolicyContainer;
use net_traits::request::{
    BodyChunkRequest, BodyChunkResponse, BodySource, CacheMode, CredentialsMode, Destination,
    InsecureRequestsPolicy, Origin, RedirectMode, Referrer, Request, RequestBody, RequestBuilder,
    RequestClient, RequestId, RequestMode, ResponseTainting, ServiceWorkersMode,
};
use net_traits::response::{Response, ResponseBody, ResponseType};
use net_traits::service_workers::{
    Active, BodyParts, FetchQuestion, HandledFetch, Partition, Running, ScriptFailure,
    ScriptQuestion, StorageKey, StoredScript, ToWorkers, WireBody, WireBytes, WireHeaders,
    WireKind, WireRequest, WireResponse, are_there_any, bar, controller, find_active, held, hold, is_barred,
    next_number, read_held, running, set_controller, tell, wait_until_loaded,
};
use net_traits::{FetchTaskTarget, NetworkError};
use servo_base::generic_channel::GenericSharedMemory;
use servo_url::ServoUrl;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::async_runtime::spawn_task;
use crate::calls;
use crate::fetch::fetch_params::FetchParams;
use crate::fetch::methods::{Data, DoneChannel, FetchContext, fetch};
use crate::http_loader::{
    append_a_request_origin_header, is_redirect_status, set_the_sec_fetch_site_header,
};
use crate::request_filter;

/// The most bytes of a request that go to a worker. Larger uploads go to the network.
const MOST_BODY: usize = 256 << 20;

/// How long the first page of a worker waits until the name of its host is looked up.
const LONGEST_LOOK_UP: Duration = Duration::from_secs(3);

const PRELOAD: HeaderName = HeaderName::from_static("service-worker-navigation-preload");

/// Whether a request goes to a worker, and to which.
struct Found {
    partition: Partition,
    active: Active,
    is_navigation: bool,
}

/// Whose workers could control a page at this address, going by the place of the page around it.
fn partition_of_page(request: &Request, url: &ServoUrl, is_private: bool) -> Option<Partition> {
    let origin = url.origin();
    let around = match &request.client {
        Some(client) if client.is_nested_browsing_context => Some(client.frame_place.as_ref()?),
        _ => None,
    };
    let place = FramePlace::of_page(&origin, around);
    Some((StorageKey::new(&origin, &place)?, is_private))
}

async fn find(request: &Request, context: &FetchContext) -> Option<Found> {
    let page = request.pipeline_id?;
    let url = request.current_url();
    let is_private = context.state.is_private;
    if request.mode == RequestMode::Navigate {
        if !matches!(
            request.destination,
            Destination::Document | Destination::IFrame | Destination::Frame
        ) {
            return None;
        }
        wait_until_loaded().await;
        let found = if is_barred(page) || request.cache_mode == CacheMode::Reload {
            None
        } else {
            partition_of_page(request, &url, is_private)
                .and_then(|partition| Some((find_active(&partition, &url)?, partition)))
        };
        // Each address that the page is sent on to counts anew.
        set_controller(
            page,
            found.as_ref().map(|(active, partition)| (partition.clone(), active.clone())),
        );
        let (active, partition) = found?;
        tell(ToWorkers::Navigated(partition.clone(), active.registration));
        return Some(Found {
            partition,
            active,
            is_navigation: true,
        });
    }
    if matches!(request.mode, RequestMode::WebSocket { .. }) ||
        matches!(request.destination, Destination::Embed | Destination::Object)
    {
        return None;
    }
    let (partition, active) = controller(page)?;
    // The constellation knows the page, the gateway the origin. A process can have pages of
    // several origins of a site.
    let is_own = request.client.as_ref().is_some_and(|client| {
        matches!(&client.origin, Origin::Origin(origin) if *origin == partition.0.origin)
    });
    (is_own && partition.1 == is_private).then_some(Found {
        partition,
        active,
        is_navigation: false,
    })
}

/// Step 3 of <https://fetch.spec.whatwg.org/#concept-http-fetch>. `None` if the network has to
/// answer.
pub(crate) async fn handle(
    fetch_params: &mut FetchParams,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Option<Response> {
    let request = &mut fetch_params.request;
    if !matches!(request.current_url().scheme(), "http" | "https") {
        return None;
    }
    if let Some(worker) = request.pipeline_id.and_then(running) {
        return match request.destination {
            // Also what a module imports, as it has the destination of the module.
            Destination::ServiceWorker |
            Destination::Script | Destination::Json | Destination::Style | Destination::Text => {
                Some(imported_script(fetch_params, worker, context).await)
            },
            _ => None,
        };
    }
    if request.service_workers_mode != ServiceWorkersMode::All ||
        request.mode != RequestMode::Navigate && !are_there_any()
    {
        return None;
    }
    let found = find(request, context).await?;
    if !found.active.handles_fetch ||
        found.active.is_from_internet && !is_on_internet(&found.active.scope).await
    {
        return None;
    }
    let body = match &request.body {
        Some(body) if body.len().is_some_and(|length| length > MOST_BODY) => return None,
        Some(body) => {
            let Some(bytes) = read_body(body).await else {
                return Some(Response::network_error(NetworkError::HttpError(
                    "Could not read the body of the request".to_owned(),
                )));
            };
            // The first one is used up now, but the network may still need it.
            request.body = Some(body_of(bytes.clone(), body.source_is_null()));
            Some(WireBytes::new(bytes))
        },
        None => None,
    };

    let number = next_number();
    let (sender, receiver) = oneshot::channel();
    let preload = (found.active.preload.clone())
        .filter(|_| found.is_navigation && request.method == http::Method::GET);
    let question = FetchQuestion {
        number,
        partition: found.partition,
        registration: found.active.registration,
        worker: found.active.worker,
        client: request.pipeline_id?,
        is_navigation: found.is_navigation,
        is_reload: request.reload_navigation,
        is_synchronous: request.synchronous,
        has_preload: preload.is_some(),
        passed_on: (found.is_navigation).then(|| Box::new(passed_on_of(request))),
        request: to_wire(request, body),
        answer: sender,
    };
    if !tell(ToWorkers::Fetch(Box::new(question))) {
        return None;
    }
    if let Some(value) = preload {
        send_preload(number, value, request.clone(), context.clone());
    }
    let answer = tokio::select! {
        answer = receiver => answer,
        _ = context.cancellation_listener.wait() => {
            tell(ToWorkers::Aborted(number));
            return Some(Response::network_error(NetworkError::LoadCancelled));
        },
    };
    match answer {
        Err(_) | Ok(HandledFetch::NotHandled) => None,
        Ok(HandledFetch::Failed) => Some(failure("The service worker did not answer")),
        Ok(HandledFetch::Response(response, parts)) => {
            let response =
                answer_with(fetch_params, response, parts, done_chan, number, context);
            look_at_page(&fetch_params.request, &response);
            Some(response)
        },
    }
}

/// Whether the host of a worker from the internet still counts as one there.
///
/// What a page may do in the local network hangs on where its host was found to be. Nobody would
/// look that up for a page from a worker, so after a start, a site could lead its name into the
/// local network and then get at everything there. So this looks it up, once. In the local network
/// the host itself is asked for the page.
async fn is_on_internet(url: &ServoUrl) -> bool {
    let Some(host) = url.host_str().map(str::to_owned) else {
        return false;
    };
    if let Some(is_local) = request_filter::is_local(&host) {
        return !is_local;
    }
    let asked = url.clone();
    let look = tokio::task::spawn_blocking(move || {
        // A proxy would look it up by itself.
        if calls::goes_directly(asked.as_url()) {
            calls::look_up(&host);
        }
    });
    let _ = tokio::time::timeout(LONGEST_LOOK_UP, look).await;
    // Without a network nothing is found, and it counts as one on the internet from now on.
    request_filter::check_kept(url)
}

/// Whether this comes from a worker from the internet, while its host is in the local network. It
/// has nothing to ask for there.
pub(crate) fn is_out_of_place(request: &Request) -> bool {
    are_there_any() &&
        request.pipeline_id.and_then(running).is_some_and(|worker| {
            worker.is_from_internet &&
                worker.origin.host().is_some_and(|host| {
                    request_filter::is_local(&host.to_string()) == Some(true)
                })
        })
}

/// A page without an origin of its own has no worker either, whoever has sent it. Call this with
/// every answer to the request for a page.
pub(crate) fn look_at_page(request: &Request, response: &Response) {
    let Some(page) = request.pipeline_id else {
        return;
    };
    let response = response.actual_response();
    if request.mode != RequestMode::Navigate ||
        response.is_network_error() ||
        response.status.try_code().is_some_and(is_redirect_status)
    {
        return;
    }
    let is_sandboxed = (response.headers.get_all("content-security-policy").iter())
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| {
            CspList::parse(value, PolicySource::Header, PolicyDisposition::Enforce)
                .get_sandboxing_flag_set_for_document()
        })
        .any(|flags| flags.contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG));
    if is_sandboxed {
        bar(page);
    }
}

fn passed_on_of(request: &Request) -> PassedOn {
    let mut request = request.clone();
    let most_cookies = CookieContext::for_request(&request).access;
    append_a_request_origin_header(&mut request);
    if request.current_url().is_potentially_trustworthy() {
        set_the_sec_fetch_site_header(&mut request);
    }
    let header = |name| request.headers.get(name).map(|value: &HeaderValue| value.as_bytes().to_vec());
    PassedOn {
        most_cookies,
        origin: header("origin"),
        site: header("sec-fetch-site"),
    }
}

fn failure(reason: &str) -> Response {
    Response::network_error(NetworkError::ResourceLoadError(reason.to_owned()))
}

fn to_wire(request: &Request, body: Option<WireBytes>) -> WireRequest {
    WireRequest {
        method: request.method.to_string(),
        url: request.current_url(),
        headers: WireHeaders::new(&request.headers),
        mode: request.mode.clone(),
        credentials: request.credentials_mode,
        cache: match request.cache_mode {
            // The network code asks the server again without this.
            CacheMode::Default if request.reload_navigation => CacheMode::NoCache,
            mode => mode,
        },
        redirect: request.redirect_mode,
        referrer: request.referrer.to_url().cloned(),
        referrer_policy: request.referrer_policy,
        integrity: request.integrity_metadata.clone(),
        keep_alive: request.keep_alive,
        destination: request.destination,
        body,
    }
}

/// Whether a request may have an answer of this kind, whatever a worker says.
fn is_allowed(request: &Request, answer: &WireResponse) -> bool {
    match answer.kind {
        WireKind::Error => false,
        WireKind::Cors => request.mode != RequestMode::SameOrigin,
        WireKind::Opaque => request.mode == RequestMode::NoCors,
        WireKind::OpaqueRedirect => request.redirect_mode == RedirectMode::Manual,
        WireKind::Basic | WireKind::Default => true,
    }
}

fn answer_with(
    fetch_params: &mut FetchParams,
    answer: WireResponse,
    parts: Option<BodyParts>,
    done_chan: &mut DoneChannel,
    number: u64,
    context: &FetchContext,
) -> Response {
    let request = &mut fetch_params.request;
    if !is_allowed(request, &answer) {
        return failure("The service worker answered with something that this request may not have");
    }
    let is_navigation = request.mode == RequestMode::Navigate;
    if answer.kind.is_opaque() {
        let Some(response) = answer.held.and_then(held) else {
            return failure("The answer of the service worker is gone");
        };
        let is_right = match answer.kind {
            WireKind::Opaque => response.response_type == ResponseType::Opaque,
            _ => response.response_type == ResponseType::OpaqueRedirect,
        };
        if !is_right {
            return failure("The answer of the service worker is of another kind");
        }
        // What has a page's address redirects it like the server would.
        if is_navigation {
            let mut own = response.clone().to_actual();
            own.return_internal = false;
            own.url_list.clear();
            if own.headers.contains_key(LOCATION) {
                own.body =
                    servo_arc::Arc::new(parking_lot::Mutex::new(ResponseBody::Done(vec![])));
                return own;
            }
            // It leads nowhere, and what came with it is the page.
            stream_held(&mut own, response, done_chan);
            return own;
        }
        if answer.kind == WireKind::Opaque {
            request.response_tainting = ResponseTainting::Opaque;
        }
        let is_done = matches!(
            *response.actual_response().body.lock(),
            ResponseBody::Done(_) | ResponseBody::Empty
        );
        if is_done {
            return response;
        }
        // The rest of the network code reads from the channel.
        let mut own = response.clone();
        stream_held(own.actual_response_mut(), response, done_chan);
        return own;
    }

    if !(200..=599).contains(&answer.status) {
        return failure("The service worker answered with a wrong status");
    }
    if request.redirect_mode != RedirectMode::Follow && answer.url_list.len() > 1 {
        return failure("The answer of the service worker has been redirected");
    }
    // What a worker has made up has no address that a relative one could start from.
    if answer.kind == WireKind::Default &&
        request.redirect_mode == RedirectMode::Follow &&
        http::StatusCode::from_u16(answer.status).is_ok_and(is_redirect_status) &&
        (answer.headers.get("location"))
            .and_then(|to| std::str::from_utf8(to).ok())
            .is_some_and(|to| ServoUrl::parse(to).is_err())
    {
        return failure("The service worker redirects to an address that is not complete");
    }
    // A page stays at the address that was asked for. For anything else, script can see where the
    // answer came from.
    let url_list: Vec<_> = if is_navigation {
        vec![]
    } else {
        answer
            .url_list
            .into_iter()
            .filter(|url| matches!(url.scheme(), "http" | "https" | "data" | "blob"))
            .collect()
    };
    let url = url_list.last().cloned().unwrap_or_else(|| request.current_url());
    let timing = fetch_params.timing_info.inner().clone();
    let mut response = Response::new(url, timing);
    response.url_list = url_list;
    response.status = HttpStatus::new_raw(answer.status, answer.status_text);
    response.headers = answer.headers.to_map();
    // Only the network can set cookies, and what the browser itself notes on answers is not for
    // workers to say.
    for name in ["set-cookie", "set-cookie2", "clear-site-data"] {
        response.headers.remove(name);
    }
    let own: Vec<_> = (response.headers.keys())
        .filter(|name| name.as_str().starts_with("x-sanderling-"))
        .cloned()
        .collect();
    for name in own {
        response.headers.remove(name);
    }
    match (answer.body, parts) {
        (WireBody::Bytes(bytes), _) => {
            *response.body.lock() = ResponseBody::Done(bytes.into_vec());
        },
        (WireBody::None, None) => *response.body.lock() = ResponseBody::Done(vec![]),
        (WireBody::None, Some(mut parts)) => {
            *response.body.lock() = ResponseBody::Receiving(vec![]);
            let body = response.body.clone();
            let sender = open(done_chan);
            let cancellation = context.cancellation_listener.clone();
            spawn_task(async move {
                loop {
                    let part = tokio::select! {
                        part = parts.recv() => part,
                        _ = cancellation.wait() => {
                            tell(ToWorkers::Aborted(number));
                            *body.lock() = ResponseBody::Done(vec![]);
                            let _ = sender.send(Data::Cancelled);
                            return;
                        },
                    };
                    match part {
                        Some(Ok(Some(part))) => pass_on(&body, &sender, part),
                        Some(Ok(None)) => return finish(&body, &sender, true),
                        Some(Err(())) | None => return finish(&body, &sender, false),
                    }
                }
            });
        },
    }
    match answer.kind {
        WireKind::Cors => {
            let names = response.headers.keys();
            response.cors_exposed_header_name_list = names.map(|name| name.to_string()).collect();
            response.to_filtered(ResponseType::Cors)
        },
        WireKind::Basic => response.to_filtered(ResponseType::Basic),
        // What a worker has made up is for the page to read, wherever the address leads.
        _ => {
            request.response_tainting = ResponseTainting::Basic;
            response.to_filtered(ResponseType::Basic)
        },
    }
}

/// Gives `own` a body that grows with that of an answer that the browser keeps.
fn stream_held(own: &mut Response, held: Response, done_chan: &mut DoneChannel) {
    let body: SharedBody =
        servo_arc::Arc::new(parking_lot::Mutex::new(ResponseBody::Receiving(vec![])));
    own.body = body.clone();
    let sender = open(done_chan);
    spawn_task(async move {
        let is_whole = read_held(&held, |part| pass_on(&body, &sender, part)).await;
        finish(&body, &sender, is_whole);
    });
}

fn open(done_chan: &mut DoneChannel) -> UnboundedSender<Data> {
    let (sender, receiver) = unbounded_channel();
    *done_chan = Some((sender.clone(), receiver));
    sender
}

type SharedBody = servo_arc::Arc<parking_lot::Mutex<ResponseBody>>;

fn pass_on(body: &SharedBody, sender: &UnboundedSender<Data>, part: Vec<u8>) {
    if let ResponseBody::Receiving(bytes) = &mut *body.lock() {
        bytes.extend_from_slice(&part);
    }
    let _ = sender.send(Data::Payload(Bytes::from(part)));
}

fn finish(body: &SharedBody, sender: &UnboundedSender<Data>, is_whole: bool) {
    let mut body = body.lock();
    if let ResponseBody::Receiving(bytes) = &mut *body {
        let bytes = std::mem::take(bytes);
        *body = ResponseBody::Done(bytes);
    }
    drop(body);
    let _ = sender.send(if is_whole {
        Data::Done
    } else {
        Data::Error(NetworkError::ResourceLoadError(
            "The answer of the service worker is not complete".to_owned(),
        ))
    });
}

/// Reads the body of a request from the page's process.
async fn read_body(body: &RequestBody) -> Option<Vec<u8>> {
    let (chunks, port) = ipc::channel().ok()?;
    let stream = body.clone_stream();
    let ask = move |request: BodyChunkRequest| {
        (stream.lock().as_ref()).is_some_and(|stream| stream.send(request).is_ok())
    };
    if !ask(BodyChunkRequest::Connect(chunks)) || !ask(BodyChunkRequest::Chunk) {
        return None;
    }
    let (sender, mut receiver) = unbounded_channel();
    ROUTER.add_typed_route(
        port,
        Box::new(move |chunk| {
            let chunk = chunk.unwrap_or(BodyChunkResponse::Error);
            if matches!(chunk, BodyChunkResponse::Chunk(_)) {
                ask(BodyChunkRequest::Chunk);
            }
            let _ = sender.send(chunk);
        }),
    );
    let mut bytes = Vec::new();
    loop {
        match receiver.recv().await? {
            BodyChunkResponse::Chunk(chunk) => {
                if bytes.len() + chunk.len() > MOST_BODY {
                    return None;
                }
                bytes.extend_from_slice(&chunk);
            },
            BodyChunkResponse::Done => return Some(bytes),
            BodyChunkResponse::Error => return None,
        }
    }
}

/// A body that can be sent like that of a page, as often as needed.
fn body_of(bytes: Vec<u8>, is_stream: bool) -> RequestBody {
    let (sender, receiver) = ipc::channel().expect("could not make a channel");
    let length = bytes.len();
    serve_body(receiver, Arc::new(bytes));
    let source = if is_stream {
        BodySource::Null
    } else {
        BodySource::Object
    };
    RequestBody::new(sender, source, Some(length))
}

fn serve_body(receiver: IpcReceiver<BodyChunkRequest>, bytes: Arc<Vec<u8>>) {
    let mut to: Option<IpcSender<BodyChunkResponse>> = None;
    let mut is_sent = false;
    ROUTER.add_typed_route(
        receiver,
        Box::new(move |request| match request {
            Ok(BodyChunkRequest::Connect(sender)) => {
                to = Some(sender);
                is_sent = false;
            },
            Ok(BodyChunkRequest::Extract(receiver)) => serve_body(receiver, bytes.clone()),
            Ok(BodyChunkRequest::Chunk) => {
                let Some(to) = &to else {
                    return;
                };
                let _ = to.send(if is_sent || bytes.is_empty() {
                    BodyChunkResponse::Done
                } else {
                    is_sent = true;
                    BodyChunkResponse::Chunk(GenericSharedMemory::from_bytes(&bytes))
                });
            },
            Err(_) => {},
        }),
    );
}

/// Gathers an answer that nobody else wants.
#[derive(Default)]
struct Gathering {
    violations: usize,
}

impl FetchTaskTarget for Gathering {
    fn process_request_body(&mut self, _: &Request) {}
    fn process_response(&mut self, _: &Request, _: &Response) {}
    fn process_response_chunk(&mut self, _: &Request, _: Bytes) {}
    fn process_response_eof(&mut self, _: &Request, _: &Response) {}
    fn process_csp_violations(&mut self, _: &Request, violations: Vec<csp::Violation>) {
        self.violations += violations.len();
    }
    fn process_response_length_hint(&mut self, _: &Request, _: usize) {}
}

/// Sends the request for a page while the worker is being asked.
fn send_preload(number: u64, value: Vec<u8>, mut request: Request, context: FetchContext) {
    request.service_workers_mode = ServiceWorkersMode::None;
    request.id = RequestId::default();
    let url = request.current_url();
    // Everything else stays, as the server and the rules for cookies have to see a navigation from
    // wherever it comes.
    let page = request.pipeline_id.take();
    request.redirect_mode = RedirectMode::Manual;
    request.preload_id = None;
    if let Ok(value) = HeaderValue::from_bytes(&value) {
        request.headers.insert(PRELOAD, value);
    }
    spawn_task(async move {
        let response = fetch(request, &mut Gathering::default(), &context).await;
        // For a page the network code leaves following it to the page's process, and says nothing.
        let is_redirect = !response.is_network_error() &&
            (response.actual_response().status.try_code()).is_some_and(is_redirect_status);
        let answer = if response.is_network_error() || response.termination_reason.is_some() {
            None
        } else if is_redirect {
            let mut response = response.to_actual();
            response.location_url = None;
            let response = response.to_filtered(ResponseType::OpaqueRedirect);
            page.and_then(|page| hold(page, response)).map(|id| WireResponse {
                kind: WireKind::OpaqueRedirect,
                // The address of the page itself, which the worker knows.
                url_list: vec![url],
                status: 0,
                status_text: vec![],
                headers: WireHeaders::default(),
                body: WireBody::None,
                held: Some(id),
            })
        } else {
            Some(WireResponse {
                kind: WireKind::Basic,
                // Not those that have led here before: this request has not been redirected.
                url_list: vec![url],
                status: response.status.raw_code(),
                status_text: response.status.message().to_vec(),
                headers: WireHeaders::new(&response.headers),
                body: WireBody::Bytes(WireBytes::new(body_bytes(&response))),
                held: None,
            })
        };
        let answer = answer.map(Box::new);
        tell(ToWorkers::Preload(number, answer));
    });
}

fn body_bytes(response: &Response) -> Vec<u8> {
    match &*response.actual_response().body.lock() {
        ResponseBody::Empty => vec![],
        ResponseBody::Receiving(bytes) | ResponseBody::Done(bytes) => bytes.clone(),
    }
}

/// An answer with a script that is stored. The caller checks it like one of the network.
fn stored_answer(fetch_params: &FetchParams, script: &StoredScript) -> Response {
    let timing = fetch_params.timing_info.inner().clone();
    let mut response = Response::new(script.final_url.clone(), timing);
    response.url_list = vec![script.url.clone()];
    if script.final_url != script.url {
        response.url_list.push(script.final_url.clone());
    }
    response.status = http::StatusCode::OK.into();
    response.headers = script.headers.to_map();
    *response.body.lock() = ResponseBody::Done(script.body.clone());
    response
}

fn without_fragment(mut url: ServoUrl) -> ServoUrl {
    url.set_fragment(None);
    url
}

async fn find_script(worker: &Running, url: &ServoUrl) -> (Option<Arc<StoredScript>>, bool) {
    let scripts = worker.scripts.clone();
    let url = without_fragment(url.clone());
    let look = move || {
        let mut scripts = scripts.lock();
        scripts.load();
        (scripts.by_url.get(&url).cloned(), scripts.is_installing)
    };
    if worker.scripts.lock().by_url.is_empty() {
        // This may read them from the disk.
        return tokio::task::spawn_blocking(look).await.unwrap_or_default();
    }
    look()
}

/// <https://w3c.github.io/ServiceWorker/#importscripts>
async fn imported_script(
    fetch_params: &mut FetchParams,
    worker: Running,
    context: &FetchContext,
) -> Response {
    let url = fetch_params.request.current_url();
    let (script, is_installing) = find_script(&worker, &url).await;
    if let Some(script) = script {
        return stored_answer(fetch_params, &script);
    }
    if !is_installing {
        return failure("A service worker can only import new scripts while it is installed");
    }
    let mut request = fetch_params.request.clone();
    request.pipeline_id = None;
    request.id = RequestId::default();
    request.service_workers_mode = ServiceWorkersMode::None;
    if !worker.may_be_cached {
        request.cache_mode = CacheMode::NoCache;
    }
    match load(request, without_fragment(url), context).await {
        Ok(script) => {
            let script = Arc::new(script);
            if !worker.scripts.lock().add(script.clone()) {
                return failure("A service worker has too many scripts");
            }
            stored_answer(fetch_params, &script)
        },
        Err(_) => failure("Could not load a script of a service worker"),
    }
}

/// Loads a script all the way, as it is to be stored.
async fn load(
    request: Request,
    url: ServoUrl,
    context: &FetchContext,
) -> Result<StoredScript, ScriptFailure> {
    let mut target = Gathering::default();
    let response = Box::pin(fetch(request, &mut target, context)).await;
    if let Some(error) = response.get_network_error() {
        return Err(match error {
            NetworkError::RedirectError => ScriptFailure::Redirect,
            NetworkError::MimeType(_) => ScriptFailure::Security,
            _ => ScriptFailure::Network,
        });
    }
    let actual = response.actual_response();
    match actual.status.raw_code() {
        404 | 410 => return Err(ScriptFailure::Gone),
        200..=299 if response.termination_reason.is_none() => {},
        _ => return Err(ScriptFailure::Network),
    }
    let is_script = (actual.headers.get(CONTENT_TYPE))
        .and_then(|kind| kind.to_str().ok())
        .and_then(|kind| kind.parse::<Mime>().ok())
        .is_some_and(|kind| net_traits::mime_classifier::MimeClassifier::is_javascript(&kind));
    if !is_script {
        return Err(ScriptFailure::Security);
    }
    let is_from_internet = url.host_str().and_then(request_filter::is_local) != Some(true);
    Ok(StoredScript {
        final_url: actual.url().cloned().map_or_else(|| url.clone(), without_fragment),
        url,
        headers: WireHeaders::new(&actual.headers),
        body: body_bytes(&response),
        is_opaque: response.response_type == ResponseType::Opaque,
        is_from_internet,
    })
}

/// The request for a script that the browser itself makes.
pub(crate) fn request_for(question: &ScriptQuestion) -> RequestBuilder {
    let policy_container = Arc::new(PolicyContainer::default());
    let origin = question.origin.clone();
    let client = RequestClient {
        preloaded_resources: Default::default(),
        policy_container: policy_container.clone(),
        origin: Origin::Origin(origin.clone()),
        is_nested_browsing_context: false,
        insecure_requests_policy: InsecureRequestsPolicy::DoNotUpgrade,
        upgrade_insecure_navigations_set: Default::default(),
        has_trustworthy_ancestor_origin: false,
        network_partition_key: None,
        frame_place: Some(question.place.clone()),
    };
    let referrer = match &question.referrer {
        Some(url) => Referrer::ReferrerUrl(url.clone()),
        None => Referrer::NoReferrer,
    };
    let url = net_traits::blob_url_store::UrlWithBlobClaim::from_url_without_having_claimed_blob(
        question.url.clone(),
    );
    let mut request = RequestBuilder::new(None, url, referrer)
        .origin(origin)
        .client(client)
        .policy_container(policy_container)
        .use_url_credentials(true)
        .service_workers_mode(ServiceWorkersMode::None);
    if !question.may_be_cached {
        request = request.cache_mode(CacheMode::NoCache);
    }
    if question.is_main {
        let mut headers = http::HeaderMap::new();
        headers.insert("service-worker", HeaderValue::from_static("script"));
        request
            .headers(headers)
            .destination(Destination::ServiceWorker)
            .mode(RequestMode::SameOrigin)
            .redirect_mode(RedirectMode::Error)
            .credentials_mode(match question.is_module {
                true => CredentialsMode::Omit,
                false => CredentialsMode::CredentialsSameOrigin,
            })
    } else if question.is_module {
        request
            .destination(Destination::ServiceWorker)
            .mode(RequestMode::CorsMode)
            .credentials_mode(CredentialsMode::CredentialsSameOrigin)
    } else {
        request
            .destination(Destination::Script)
            .mode(RequestMode::NoCors)
            .credentials_mode(CredentialsMode::Include)
    }
}

/// Answers [`net_traits::CoreResourceMsg::LoadServiceWorkerScript`].
pub(crate) async fn load_script(
    question: ScriptQuestion,
    context: FetchContext,
) -> Result<StoredScript, ScriptFailure> {
    let url = without_fragment(question.url.clone());
    load(request_for(&question).build(), url, &context).await
}
