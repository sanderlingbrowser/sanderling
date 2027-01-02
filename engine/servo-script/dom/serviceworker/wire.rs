/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: requests and responses of scripts as plain data, and back again, for
//! caches and for the `fetch` event. To read a body first, see
//! [`crate::fetch::body::read_whole_body`].

use http::Method;
use js::context::JSContext;
use net_traits::http_status::HttpStatus;
use net_traits::request::{Destination, Referrer, RequestMode};
use net_traits::service_workers::{
    WireBody, WireBytes, WireHeaders, WireKind, WireRequest, WireResponse,
};

use crate::dom::bindings::codegen::Bindings::RequestBinding::RequestMethods;
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{ResponseMethods, ResponseType};
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::headers::Guard;
use crate::dom::request::{Request, net_request_from_global};
use crate::dom::response::Response;
use crate::dom::stream::readablestream::ReadableStream;
use crate::fetch::body::{BodySource, ExtractedBody};

pub(crate) fn wire_request(
    cx: &mut JSContext,
    request: &Request,
    body: Option<Vec<u8>>,
) -> WireRequest {
    // The headers that the script sees and may have changed, not those in the inner request.
    let headers = WireHeaders::new(&request.Headers(cx).get_headers_list());
    let request = request.request();
    WireRequest {
        method: request.method.to_string(),
        url: request.url(),
        headers,
        mode: request.mode.clone(),
        credentials: request.credentials_mode,
        cache: request.cache_mode,
        redirect: request.redirect_mode,
        referrer: match &request.referrer {
            Referrer::NoReferrer => None,
            Referrer::Client(url) | Referrer::ReferrerUrl(url) => Some(url.clone()),
        },
        referrer_policy: request.referrer_policy,
        integrity: request.integrity_metadata.clone(),
        keep_alive: request.keep_alive,
        destination: request.destination,
        body: body.map(WireBytes::new),
    }
}

pub(crate) fn request_from_wire(
    cx: &mut JSContext,
    global: &GlobalScope,
    wire: WireRequest,
    guard: Guard,
) -> DomRoot<Request> {
    let mut request = net_request_from_global(global, wire.url);
    request.method = Method::from_bytes(wire.method.as_bytes()).unwrap_or(Method::GET);
    request.headers = wire.headers.to_map();
    request.mode = match wire.mode {
        // Scripts cannot see these, and `Request.mode` has no word for it.
        RequestMode::WebSocket { .. } => RequestMode::NoCors,
        mode => mode,
    };
    request.credentials_mode = wire.credentials;
    request.cache_mode = wire.cache;
    request.redirect_mode = wire.redirect;
    request.referrer = match wire.referrer {
        Some(url) => Referrer::ReferrerUrl(url),
        None => Referrer::NoReferrer,
    };
    request.referrer_policy = wire.referrer_policy;
    request.integrity_metadata = wire.integrity;
    request.keep_alive = wire.keep_alive;
    request.destination = match wire.destination {
        // `Request.destination` has no words for these here.
        Destination::ServiceWorker | Destination::AudioWorklet | Destination::PaintWorklet => {
            Destination::None
        },
        destination => destination,
    };

    let mut stream = None;
    if let Some(bytes) = wire.body {
        let total_bytes = bytes.len();
        if let Some(whole) = stream_of(cx, global, bytes) {
            let body = ExtractedBody {
                stream: whole,
                source: BodySource::Object,
                total_bytes: Some(total_bytes),
                content_type: None,
            };
            // So that the script can also pass the request on to `fetch()`.
            let (net_body, whole) = body.into_net_request_body(cx);
            request.body = Some(net_body);
            stream = Some(whole);
        }
    }
    Request::from_browser(cx, global, request, guard, stream.as_deref())
}

/// Read the body first, with [`crate::fetch::body::read_whole_body`], and put it into the result,
/// unless `response.body()` is `None`.
pub(crate) fn wire_response_without_body(cx: &mut JSContext, response: &Response) -> WireResponse {
    let kind = match response.Type() {
        ResponseType::Basic => WireKind::Basic,
        ResponseType::Cors => WireKind::Cors,
        ResponseType::Default => WireKind::Default,
        ResponseType::Error => WireKind::Error,
        ResponseType::Opaque => WireKind::Opaque,
        ResponseType::Opaqueredirect => WireKind::OpaqueRedirect,
    };
    if kind.is_opaque() {
        return WireResponse {
            kind,
            url_list: Vec::new(),
            status: 0,
            status_text: Vec::new(),
            headers: WireHeaders::default(),
            body: WireBody::None,
            held: response.held(),
        };
    }
    let mut url_list: Vec<_> = response.final_url().into_iter().collect();
    if response.Redirected() {
        // A page does not know the addresses before the last one, only that there were some.
        url_list.extend(url_list.first().cloned());
    }
    WireResponse {
        kind,
        url_list,
        status: response.Status(),
        status_text: response.StatusText().to_vec(),
        headers: WireHeaders::new(&response.Headers(cx).get_headers_list()),
        body: WireBody::None,
        held: None,
    }
}

pub(crate) fn response_from_wire(
    cx: &mut JSContext,
    global: &GlobalScope,
    wire: WireResponse,
) -> DomRoot<Response> {
    let response = Response::new(cx, global);
    // Only there if the page or worker knows it anyway.
    let opaque_url = wire.url_list.first().cloned().filter(|_| wire.kind.is_opaque());
    let kind = match wire.kind {
        WireKind::Basic => ResponseType::Basic,
        WireKind::Cors => ResponseType::Cors,
        WireKind::Default => ResponseType::Default,
        WireKind::Error => ResponseType::Error,
        WireKind::Opaque => ResponseType::Opaque,
        WireKind::OpaqueRedirect => ResponseType::Opaqueredirect,
    };
    if matches!(
        wire.kind,
        WireKind::Basic | WireKind::Cors | WireKind::Default
    ) {
        // `new_raw` does not accept any other.
        if (100..=599).contains(&wire.status) {
            response.set_status(&HttpStatus::new_raw(wire.status, wire.status_text));
        } else {
            response.set_status(&HttpStatus::new_error());
        }
        response.Headers(cx).set_headers(wire.headers.to_map());
        response.set_redirected(wire.url_list.len() > 1);
        if let Some(url) = wire.url_list.into_iter().next_back() {
            response.set_final_url(url);
        }
        if let WireBody::Bytes(bytes) = wire.body {
            let stream = stream_of(cx, global, bytes);
            response.set_body_stream(stream.as_deref());
        }
    }
    // This also empties what scripts may not see of the other kinds.
    response.set_type(cx, kind);
    if wire.kind.is_opaque() {
        response.set_held(wire.held);
        if let Some(url) = opaque_url {
            response.set_final_url(url);
        }
    }
    response.Headers(cx).set_guard(Guard::Immutable);
    response
}

fn stream_of(
    cx: &mut JSContext,
    global: &GlobalScope,
    bytes: WireBytes,
) -> Option<DomRoot<ReadableStream>> {
    let bytes = bytes.into_vec();
    let stream = ReadableStream::new_from_bytes_with_byte_reading_support(cx, global, bytes);
    if stream.is_err() {
        warn!("Could not make a stream for a body");
    }
    stream.ok()
}
