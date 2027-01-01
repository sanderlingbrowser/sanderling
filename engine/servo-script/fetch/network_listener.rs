/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use content_security_policy::Violation;
use js::context::JSContext;
use mime::{self, Mime};
use net_traits::image_cache::{ImageCache, PendingImageId};
use net_traits::request::RequestId;
use net_traits::{
    BoxedFetchCallback, FetchMetadata, FetchResponseMsg, Metadata, NetworkError,
    ResourceFetchTiming, ResourceTimingType,
};
use servo_url::ServoUrl;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::globalscope::GlobalScope;
use crate::dom::performance::performanceentry::PerformanceEntry;
use crate::dom::performance::performanceresourcetiming::{
    InitiatorType, PerformanceResourceTiming,
};
use crate::tasks::task_source::SendableTaskSource;

pub(crate) trait ResourceTimingListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl);
}

pub(crate) fn submit_timing<T: ResourceTimingListener>(
    cx: &mut JSContext,
    global: &GlobalScope,
    listener: &T,
    result: &Result<(), NetworkError>,
    resource_timing: &ResourceFetchTiming,
) {
    // https://www.w3.org/TR/resource-timing/#resources-included-in-the-performanceresourcetiming-interface
    // If a resource fetch is aborted because it failed a fetch precondition
    // (e.g. mixed content, CORS restriction, CSP policy, etc), then this resource
    // will not be included as a PerformanceResourceTiming object in
    // the Performance Timeline.
    if let Err(error) = &result &&
        error.is_permanent_failure()
    {
        return;
    }

    // Resource timings should only be submitted for the initial preload request,
    // not for the request that consumes the preload: https://github.com/whatwg/html/issues/12047
    if resource_timing.preloaded {
        return;
    }
    // TODO Resources for which the fetch was initiated, but was later aborted
    // (e.g. due to a network error) MAY be included as PerformanceResourceTiming
    // objects in the Performance Timeline and MUST contain initialized attribute
    // values for processed substeps of the processing model.
    if resource_timing.timing_type != ResourceTimingType::Resource &&
        resource_timing.timing_type != ResourceTimingType::Error
    {
        warn!(
            "Submitting non-resource ({:?}) timing as resource",
            resource_timing.timing_type
        );
        return;
    }

    let (initiator_type, url) = listener.resource_timing_information();
    if initiator_type == InitiatorType::Other {
        warn!("Ignoring InitiatorType::Other resource {:?}", url);
        return;
    }

    submit_timing_data(cx, global, url, initiator_type, resource_timing);
}

pub(crate) fn submit_timing_data(
    cx: &mut JSContext,
    global: &GlobalScope,
    url: ServoUrl,
    initiator_type: InitiatorType,
    resource_timing: &ResourceFetchTiming,
) {
    let performance_entry =
        PerformanceResourceTiming::new(cx, global, url, initiator_type, resource_timing);
    global
        .performance(cx)
        .queue_entry(performance_entry.upcast::<PerformanceEntry>());
}

/// Check status from the optional response metadata, treating a
/// missing status as a resource load error.
pub(crate) fn check_response_status(metadata: Option<&Metadata>) -> Result<(), NetworkError> {
    let Some(status) = metadata.map(|metadata| &metadata.status) else {
        return Err(NetworkError::ResourceLoadError(
            "No http status code received".to_owned(),
        ));
    };
    if status.is_success() {
        Ok(())
    } else {
        Err(NetworkError::ResourceLoadError(format!(
            "HTTP error code {}",
            status.code()
        )))
    }
}

pub(crate) trait FetchResponseListener: Send + 'static {
    /// A gating mechanism that runs before invoking the listener methods on the target
    /// thread. If the `should_invoke` method returns false, the listener does not receive
    /// the notification.
    fn should_invoke(&self) -> bool {
        true
    }

    fn process_request_body(&mut self, global: &GlobalScope, request_id: RequestId);
    fn process_response(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        metadata: Result<FetchMetadata, NetworkError>,
    );
    fn process_response_chunk(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        chunk: Bytes,
    );
    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    );
    fn process_csp_violations(
        &mut self,
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        violations: Vec<Violation>,
    );

    fn process_content_length(&mut self, _request_id: RequestId, _size: usize) {}

    /// Added for Sanderling: the image that this response is for, if it can go to the image cache
    /// without waiting for the target thread.
    fn image_to_load(&self) -> Option<ImageToLoad> {
        None
    }
}

/// Added for Sanderling: passes the response for an image to the image cache as it arrives. The
/// script thread is often busy for a long time while a page loads, and the image is decoded and
/// ready in the meantime.
pub(crate) struct ImageToLoad {
    image_cache: Arc<dyn ImageCache>,
    id: PendingImageId,
    /// Whether nothing more of this response goes to the image cache.
    is_ignored: bool,
}

impl ImageToLoad {
    pub(crate) fn new(image_cache: Arc<dyn ImageCache>, id: PendingImageId) -> Self {
        Self {
            image_cache,
            id,
            is_ignored: false,
        }
    }

    fn notify(&mut self, message: FetchResponseMsg) {
        // A series of images in one response is not supported.
        if let FetchResponseMsg::ProcessResponse(_, Ok(metadata)) = &message &&
            let Some(content_type) = &metadata.metadata().content_type
        {
            let mime: Mime = content_type.clone().into_inner().into();
            self.is_ignored =
                mime.type_() == mime::MULTIPART && mime.subtype().as_str() == "x-mixed-replace";
        }
        if !self.is_ignored {
            self.image_cache.notify_pending_response(self.id, message);
        }
    }
}

/// The part of a message that the image cache has a use for.
fn message_for_image(message: &FetchResponseMsg) -> Option<FetchResponseMsg> {
    match message {
        FetchResponseMsg::ProcessResponse(id, metadata) => {
            Some(FetchResponseMsg::ProcessResponse(*id, metadata.clone()))
        },
        FetchResponseMsg::ProcessResponseChunk(id, data) => {
            Some(FetchResponseMsg::ProcessResponseChunk(*id, data.clone()))
        },
        FetchResponseMsg::ProcessResponseEOF(id, result, timing) => Some(
            FetchResponseMsg::ProcessResponseEOF(*id, result.clone(), timing.clone()),
        ),
        FetchResponseMsg::ProcessContentLength(id, size) => {
            Some(FetchResponseMsg::ProcessContentLength(*id, *size))
        },
        FetchResponseMsg::ProcessRequestBody(..) | FetchResponseMsg::ProcessCspViolations(..) => {
            None
        },
    }
}

/// An off-thread sink for async network event tasks. All such events are forwarded to
/// a target thread, where they are invoked on the provided context object.
pub(crate) struct NetworkListener<Listener: FetchResponseListener> {
    pub(crate) context: Arc<Mutex<Option<Listener>>>,
    pub(crate) task_source: SendableTaskSource,
    image: Option<ImageToLoad>,
}

impl<Listener: FetchResponseListener> NetworkListener<Listener> {
    pub(crate) fn new(context: Listener, task_source: SendableTaskSource) -> Self {
        Self {
            image: context.image_to_load(),
            context: Arc::new(Mutex::new(Some(context))),
            task_source,
        }
    }

    pub(crate) fn notify(&mut self, message: FetchResponseMsg) {
        let context = self.context.clone();
        let message_for_image = self
            .image
            .as_ref()
            .and_then(|_| message_for_image(&message));

        self.task_source
            .queue(task!(network_listener_response: move |cx| {
                // Sanderling: invalidate cached `document.cookie` whenever an HTTP response
                // carried `Set-Cookie` (even if the listener no longer wants callbacks, since
                // the network process already updated the cookie jar).
                if let FetchResponseMsg::ProcessResponse(_, Ok(ref meta)) = message &&
                    meta.has_set_cookie()
                {
                    crate::event_loop::known_cookies::forget();
                }

                let mut context = context.lock().unwrap();
                let Some(fetch_listener) = &mut *context else {
                    return;
                };

                // Note: This relies on the task queue to properly enter the realm of the global
                // scope of a task before running it.
                let Some(global) = GlobalScope::current() else {
                    return;
                };

                let is_eof = matches!(message, FetchResponseMsg::ProcessResponseEOF(..));
                let request_id = message.request_id();

                if fetch_listener.should_invoke() {
                    match message {
                        FetchResponseMsg::ProcessRequestBody(request_id) => {
                            fetch_listener.process_request_body(&global, request_id)
                        },
                        FetchResponseMsg::ProcessResponse(request_id, meta) => {
                            fetch_listener.process_response(cx, &global, request_id, meta)
                        },
                        FetchResponseMsg::ProcessResponseChunk(request_id, data) => {
                            fetch_listener.process_response_chunk(
                                cx,
                                &global,
                                request_id,
                                data.into_bytes(),
                            )
                        },
                        FetchResponseMsg::ProcessResponseEOF(request_id, result, timing) => {
                            if let Some(fetch_listener) = context.take() {
                                fetch_listener.process_response_eof(cx, &global, request_id, result, timing);
                            };
                        },
                        FetchResponseMsg::ProcessCspViolations(request_id, violations) => {
                            fetch_listener.process_csp_violations(cx, &global, request_id, violations)
                        },
                        FetchResponseMsg::ProcessContentLength(request_id, size) => { fetch_listener.process_content_length(request_id, size) },
                    }
                }

                if is_eof {
                    global
                        .fetch_group_mut()
                        .mark_fetch_request_as_done(&request_id);
                }
            }));

        // After the task above, so that scripts learn of the response before they learn of the image.
        if let (Some(image), Some(message)) = (&mut self.image, message_for_image) {
            image.notify(message);
        }
    }

    pub(crate) fn into_callback(mut self) -> BoxedFetchCallback {
        Box::new(move |response_msg| self.notify(response_msg))
    }
}
