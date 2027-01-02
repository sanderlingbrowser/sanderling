/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::cmp::max;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use accesskit::ActionRequest;
use crossbeam_channel::{Receiver, Sender, unbounded};
pub use embedder_traits::*;
use embedder_traits::extension_clipboard::clipboard_access;
use env_logger::Builder as EnvLoggerBuilder;
use fonts::{SystemFontService, SystemFontServiceProxy};
#[cfg(all(
    feature = "multiprocess",
    not(target_os = "windows"),
    not(target_os = "ios"),
    not(target_os = "android"),
    not(target_arch = "arm"),
    not(target_arch = "aarch64"),
    not(target_arch = "riscv32"),
    not(target_arch = "riscv64"),
    not(target_env = "ohos"),
))]
use gaol::sandbox::{ChildSandbox, ChildSandboxMethods};
#[cfg(feature = "multiprocess")]
use ipc_channel::ipc::{self, IpcSender};
use layout::LayoutFactoryImpl;
#[cfg(feature = "multiprocess")]
use layout_api::ScriptThreadFactory;
use log::{Log, Metadata, Record, debug, warn};
use media::{GlApi, NativeDisplay, WindowGLContext};
use net::embedder::NetToEmbedderMsg;
#[cfg(feature = "multiprocess")]
use net::image_cache::ImageCacheFactoryImpl;
use net::protocols::ProtocolRegistry;
use net::resource_thread::new_resource_threads;
#[cfg(feature = "multiprocess")]
use net_traits::{FetchThread, page_policies};
use net_traits::ResourceThreads;
use paint::{InitialPaintState, Paint};
pub use paint_api::rendering_context::RenderingContext;
use paint_api::{CrossProcessPaintApi, PaintMessage, PaintProxy};
use profile::{mem as profile_mem, time as profile_time};
use profile_traits::mem::MemoryReportResult;
#[cfg(feature = "multiprocess")]
use profile_traits::mem::{ProfilerMsg, Reporter};
use profile_traits::{mem, time};
use rustc_hash::FxHashMap;
use script::JSEngineSetup;
#[cfg(feature = "multiprocess")]
#[cfg(feature = "multiprocess")]
use servo_background_hang_monitor::HangMonitorRegister;
#[cfg(all(feature = "multiprocess", unix))]
use servo_base::generic_channel::GenericReceiver;
#[cfg(feature = "bluetooth")]
use servo_base::generic_channel::GenericSender;
use servo_base::generic_channel::{GenericCallback, RoutedReceiver, SendError};
pub use servo_base::id::WebViewId;
use servo_base::id::{EMBEDDER_PIPELINE_NAMESPACE_ID, PipelineId, PipelineNamespace};
#[cfg(feature = "bluetooth")]
use servo_bluetooth::BluetoothThreadFactory;
#[cfg(feature = "bluetooth")]
use servo_bluetooth_traits::BluetoothRequest;
use servo_config::opts::{DiagnosticsLoggingOption, Opts};
use servo_config::prefs::{PrefValue, Preferences};
use servo_config::{opts, pref, prefs};
#[cfg(feature = "multiprocess")]
use servo_constellation::UnprivilegedContent;
#[cfg(all(
    feature = "multiprocess",
    not(target_os = "windows"),
    not(target_os = "ios"),
    not(target_os = "android"),
    not(target_arch = "arm"),
    not(target_arch = "aarch64"),
    not(target_arch = "riscv32"),
    not(target_arch = "riscv64"),
    not(target_env = "ohos"),
))]
use servo_constellation::content_process_sandbox_profile;
use servo_constellation::{
    Constellation, ConstellationToEmbedderMsg, FromEmbedderLogger, InitialConstellationState,
    is_active,
};
#[cfg(feature = "multiprocess")]
use servo_constellation::{FromScriptLogger, NewScriptEventLoopProcessInfo};
use servo_constellation_traits::{EmbedderToConstellationMessage, ProcessUse};
#[cfg(feature = "multiprocess")]
use servo_constellation_traits::ScriptToConstellationSender;
use servo_geometry::{
    DeviceIndependentIntRect, convert_rect_to_css_pixel, convert_size_to_css_pixel,
};
use servo_media::ServoMedia;
use servo_url::ImmutableOrigin;
use servo_url::outside::OutsideLink;
use servo_media::player::context::GlContext;
use storage::new_storage_threads;
use storage_traits::StorageThreads;
#[cfg(feature = "multiprocess")]
use style::global_style_data::StyleThreadPool;
#[cfg(feature = "webxr")]
use webxr::WebXrRegistry;

use crate::clipboard_delegate::{ClipboardFilesRequest, ClipboardWriteRequest, StringRequest};
#[cfg(feature = "gamepad")]
use crate::gamepad_delegate::{GamepadHapticEffectRequest, GamepadHapticEffectRequestType};
use crate::geolocation_delegate::{PositionRequest, PositionWatch};
use crate::javascript_evaluator::JavaScriptEvaluator;
use crate::network_manager::NetworkManager;
use crate::calls::Calls;
use crate::capture::{CaptureDevicesRequest, CaptureRequest};
use embedder_traits::small_window::SmallWindowMessage;
use crate::passkeys::PasskeyRequest;
use crate::proxies::ConstellationProxy;
use crate::responders::ServoErrorChannel;
use crate::servo_delegate::{DefaultServoDelegate, ServoDelegate, ServoError};
use crate::site_data_manager::{CookieOperationResponse, SiteDataManager};
use crate::webview::{MINIMUM_WEBVIEW_SIZE, WebView, WebViewInner};
use crate::webview_delegate::{
    AllowOrDenyRequest, AuthenticationRequest, BluetoothDeviceSelectionRequest, EmbedderControl,
    FilePicker, NavigationRequest, PermissionRequest, ProtocolHandlerRegistration, WebResourceLoad,
};

#[cfg(all(
    feature = "media-gstreamer",
    not(any(target_os = "android", target_env = "ohos"))
))]
mod media_platform {
    use servo_media_gstreamer::GStreamerBackend;

    use super::ServoMedia;

    #[cfg(any(windows, target_os = "macos"))]
    pub fn init() {
        ServoMedia::init_with_backend(|| {
            use servo_media::BackendInit;

            let mut plugin_dir = std::env::current_exe().unwrap();
            plugin_dir.pop();

            if cfg!(target_os = "macos") {
                plugin_dir.push("lib");
            }

            let plugin_list = crate::gstreamer_plugins::gstreamer_plugins();
            match GStreamerBackend::init_with_plugins(plugin_dir, &plugin_list) {
                Ok(backend) => return backend,
                Err(error) => {
                    log::warn!(
                        "Error initializing GStreamer: {error:?}. \
                        Trying fallback initialization."
                    );
                },
            }

            GStreamerBackend::init()
        });
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn init() {
        ServoMedia::init::<GStreamerBackend>();
    }
}

#[cfg(target_env = "ohos")]
mod media_platform {
    use servo_media_ohos::OhosBackend;

    use super::ServoMedia;
    pub fn init() {
        ServoMedia::init::<OhosBackend>();
    }
}

#[cfg(all(
    not(target_env = "ohos"),
    not(all(feature = "media-gstreamer", not(target_os = "android")))
))]
mod media_platform {
    use super::ServoMedia;
    pub fn init() {
        ServoMedia::init::<sanderling_media::SanderlingMedia>();
    }
}

#[allow(clippy::enum_variant_names)]
enum Message {
    FromNet(NetToEmbedderMsg),
    FromConstellation(ConstellationToEmbedderMsg),
    FromUnknown(EmbedderMsg),
}

/// Holds a prebuilt `crossbeam_channel::Select` over the crossbeam
/// receivers so our [`spin_event_loop`] loop doesn't rebuild it on every
/// iteration.
///
/// [`spin_event_loop`]: ServoInner::spin_event_loop
struct EmbedderMessageSelector<'a> {
    select: crossbeam_channel::Select<'a>,
    receivers: (
        &'a Receiver<EmbedderMsg>,
        &'a Receiver<NetToEmbedderMsg>,
        &'a Receiver<ConstellationToEmbedderMsg>,
    ),
}

impl<'a> EmbedderMessageSelector<'a> {
    fn new(
        embedder_receiver: &'a Receiver<EmbedderMsg>,
        net_embedder_receiver: &'a Receiver<NetToEmbedderMsg>,
        constellation_embedder_receiver: &'a Receiver<ConstellationToEmbedderMsg>,
    ) -> Self {
        let mut select = crossbeam_channel::Select::new();
        // The order of `.recv()` calls **must** match the order of fields in `receivers`.
        // In `try_recv()` we assume the `select` index matches the order of receivers in the tuple.
        let embedder_index = select.recv(embedder_receiver);
        debug_assert_eq!(embedder_index, 0);
        let net_embedder_index = select.recv(net_embedder_receiver);
        debug_assert_eq!(net_embedder_index, 1);
        let constellation_embedder_index = select.recv(constellation_embedder_receiver);
        debug_assert_eq!(constellation_embedder_index, 2);
        Self {
            select,
            receivers: (
                embedder_receiver,
                net_embedder_receiver,
                constellation_embedder_receiver,
            ),
        }
    }

    #[servo_tracing::instrument(
        level = "debug",
        name = "EmbedderMessageSelector::try_recv_one_message",
        skip_all
    )]
    fn try_recv_one_message(&mut self) -> Option<Message> {
        let operation = self.select.try_select().ok()?;
        let index = operation.index();
        if index == 0 {
            let message = operation.recv(self.receivers.0).ok()?;
            Some(Message::FromUnknown(message))
        } else if index == 1 {
            let message = operation.recv(self.receivers.1).ok()?;
            Some(Message::FromNet(message))
        } else if index == 2 {
            let message = operation.recv(self.receivers.2).ok()?;
            Some(Message::FromConstellation(message))
        } else {
            log::error!("No select operation registered for {index:?}");
            None
        }
    }
}

pub struct PendingHandledInputEvent {
    pub event_id: InputEventId,
    pub webview_id: WebViewId,
}

struct ServoInner {
    delegate: RefCell<Rc<dyn ServoDelegate>>,
    paint: Rc<RefCell<Paint>>,
    constellation_proxy: ConstellationProxy,
    embedder_receiver: Receiver<EmbedderMsg>,
    net_embedder_receiver: Receiver<NetToEmbedderMsg>,
    constellation_embedder_receiver: Receiver<ConstellationToEmbedderMsg>,
    network_manager: Rc<RefCell<NetworkManager>>,
    site_data_manager: SiteDataManager,
    /// A struct that tracks ongoing JavaScript evaluations and is responsible for
    /// calling the callback when the evaluation is complete.
    javascript_evaluator: Rc<RefCell<JavaScriptEvaluator>>,
    /// Tracks whether we are in the process of shutting down, or have shut down.
    /// This is shared with `WebView`s and the `ServoRenderer`.
    shutdown_state: Rc<Cell<ShutdownState>>,
    /// A map  [`WebView`]s that are managed by this [`Servo`] instance. These are stored
    /// as `Weak` references so that the embedding application can control their lifetime.
    /// When accessed, `Servo` will be reponsible for cleaning up the invalid `Weak`
    /// references.
    webviews: RefCell<FxHashMap<WebViewId, Weak<RefCell<WebViewInner>>>>,
    servo_errors: ServoErrorChannel,
    /// For single-process Servo instances, this field controls the initialization
    /// and deinitialization of the JS Engine. Multiprocess Servo instances have their
    /// own instance that exists in the content process instead.
    _js_engine_setup: Option<JSEngineSetup>,
    /// [`InputEventId`]s that have been handled, but for which the embedder has
    /// not been notified yet.
    pending_handled_input_events: RefCell<Vec<PendingHandledInputEvent>>,
    /// Sanderling: the pages where the mouse has come to a scroll bar or has left it. Their delegates
    /// hear of it later, as the painter is at work when it finds out.
    pending_scroll_bar_visits: RefCell<Vec<(WebViewId, bool)>>,
    /// An [`EventLoopWaker`] used to wake up the main embedder event loop.
    event_loop_waker: Box<dyn EventLoopWaker>,
    /// Geolocation watches that have been handed to a GeolocationDelegate grouped by the pipeline
    /// that asked for them.
    geolocation_watches: RefCell<FxHashMap<PipelineId, Vec<GeolocationWatchId>>>,
    /// Sanderling: for WebRTC.
    calls: RefCell<Calls>,
}

impl ServoInner {
    fn get_webview_handle(&self, id: WebViewId) -> Option<WebView> {
        self.webviews
            .borrow()
            .get(&id)
            .and_then(WebView::from_weak_handle)
    }

    /// Forget a geolocation watch, returning whether we were still tracking it.
    fn untrack_geolocation_watch(&self, watch_id: &GeolocationWatchId) -> bool {
        let mut watches = self.geolocation_watches.borrow_mut();
        let Some(pipeline_watches) = watches.get_mut(&watch_id.pipeline_id) else {
            return false;
        };
        let Some(index) = pipeline_watches.iter().position(|id| id == watch_id) else {
            return false;
        };
        pipeline_watches.swap_remove(index);
        if pipeline_watches.is_empty() {
            watches.remove(&watch_id.pipeline_id);
        }
        true
    }

    /// Tell the GeolocationDelegate to stop a watch, if we still believe it to be running.
    fn stop_geolocation_watch(&self, watch_id: &GeolocationWatchId) {
        if !self.untrack_geolocation_watch(watch_id) {
            return;
        }
        if let Some(webview) = self.get_webview_handle(watch_id.webview_id) {
            webview
                .geolocation_delegate()
                .stop_watch(webview.clone(), watch_id);
        }
    }

    #[servo_tracing::instrument(level = "debug", skip_all)]
    fn spin_event_loop(&self) -> bool {
        if self.shutdown_state.get() == ShutdownState::FinishedShuttingDown {
            return false;
        }

        {
            let paint = self.paint.borrow();
            let mut messages = Vec::new();
            while let Ok(message) = paint.receiver().try_recv() {
                match message {
                    Ok(message) => messages.push(message),
                    Err(error) => {
                        warn!("Router deserialization error: {error}. Ignoring this PaintMessage.")
                    },
                }
            }
            paint.handle_messages(messages);
        }

        let mut selector = EmbedderMessageSelector::new(
            &self.embedder_receiver,
            &self.net_embedder_receiver,
            &self.constellation_embedder_receiver,
        );
        // Only handle incoming embedder messages if `Paint` hasn't already started shutting down.
        while let Some(message) = selector.try_recv_one_message() {
            match message {
                Message::FromUnknown(message) => self.handle_embedder_message(message),
                Message::FromNet(message) => self.handle_net_embedder_message(message),
                Message::FromConstellation(message) => {
                    self.handle_constellation_embedder_message(message)
                },
            }
            if self.shutdown_state.get() == ShutdownState::FinishedShuttingDown {
                break;
            }
        }
        let visits = std::mem::take(&mut *self.pending_scroll_bar_visits.borrow_mut());
        for (webview_id, is_on_bar) in visits {
            if let Some(webview) = self.get_webview_handle(webview_id) {
                webview.set_mouse_on_scroll_bar(is_on_bar);
            }
        }
        let pending_handled_input_events =
            std::mem::take(&mut *self.pending_handled_input_events.borrow_mut());
        for PendingHandledInputEvent {
            event_id,
            webview_id,
        } in pending_handled_input_events
        {
            self.paint.borrow_mut().notify_input_event_handled(
                webview_id,
                event_id,
                InputEventResult::DispatchFailed,
            );
            if let Some(webview) = self.get_webview_handle(webview_id) {
                webview.delegate().notify_input_event_handled(
                    webview,
                    event_id,
                    InputEventResult::DispatchFailed,
                );
            }
        }

        if self.constellation_proxy.disconnected() {
            self.delegate
                .borrow()
                .notify_error(ServoError::LostConnectionWithBackend);
        }

        self.paint.borrow_mut().perform_updates();
        self.resend_accessibility_root_nodes_for_viewport_changes();
        self.send_new_frame_ready_messages();
        self.handle_delegate_errors();
        self.clean_up_destroyed_webview_handles();

        if self.shutdown_state.get() == ShutdownState::FinishedShuttingDown {
            return false;
        }

        true
    }

    /// Resend the root accessibility node for any [`WebView`] whose viewport geometry changed
    /// post-last-spin (see [`WebView::note_accessibility_viewport_changed()`]). This runs
    /// after `perform_updates` so the paint `RefCell` is no longer borrowed, and our
    /// embedder-facing methods calling into the [`WebViewDelegate`] avoid re-entrant
    /// borrows within the embedder!
    fn resend_accessibility_root_nodes_for_viewport_changes(&self) {
        // Collect handles first so the `webviews` borrow is released before we call into the
        // WebViewDelegate, which the embedder may re-enter.
        let webviews: Vec<WebView> = self
            .webviews
            .borrow()
            .values()
            .filter_map(WebView::from_weak_handle)
            .collect();
        for webview in webviews {
            if webview.take_accessibility_viewport_changed() {
                webview.send_accessibility_root_node();
            }
        }
    }

    fn send_new_frame_ready_messages(&self) {
        let webviews_needing_repaint = self.paint.borrow().webviews_needing_repaint();

        for webview in webviews_needing_repaint
            .iter()
            .filter_map(|webview_id| self.get_webview_handle(*webview_id))
        {
            webview.delegate().notify_new_frame_ready(webview);
        }
    }

    fn handle_delegate_errors(&self) {
        while let Some(error) = self.servo_errors.try_recv() {
            self.delegate.borrow().notify_error(error);
        }
    }

    fn clean_up_destroyed_webview_handles(&self) {
        // Remove any webview handles that have been destroyed and would not be upgradable.
        // Note that `retain` is O(capacity) because it visits empty buckets, so it may be worth
        // calling `shrink_to_fit` at some point to deal with cases where a long-running Servo
        // instance goes from many open webviews to only a few.
        self.webviews
            .borrow_mut()
            .retain(|_webview_id, webview| webview.strong_count() > 0);
    }

    fn finish_shutting_down(&self) {
        debug!("Servo received message that Constellation shutdown is complete");
        self.shutdown_state.set(ShutdownState::FinishedShuttingDown);
        self.paint.borrow_mut().finish_shutting_down();
    }

    fn handle_net_embedder_message(&self, message: NetToEmbedderMsg) {
        match message {
            NetToEmbedderMsg::SelectFiles(control_id, file_picker_request, response_sender) => {
                if file_picker_request.accept_current_paths_for_testing {
                    let _ = response_sender.send(Some(file_picker_request.current_paths));
                    return;
                }
                if file_picker_request.is_drop {
                    let webview = self.get_webview_handle(control_id.webview_id);
                    let files = webview.map(|webview| webview.take_dropped_files());
                    let _ = response_sender.send(files.filter(|files| !files.is_empty()));
                    return;
                }
                if file_picker_request.is_paste {
                    let webview = self.get_webview_handle(control_id.webview_id);
                    let files = webview.map(|webview| webview.take_pasted_files());
                    let _ = response_sender.send(files);
                    return;
                }
                if let Some(webview) = self.get_webview_handle(control_id.webview_id) {
                    webview.delegate().show_embedder_control(
                        webview,
                        EmbedderControl::FilePicker(FilePicker {
                            id: control_id,
                            file_picker_request,
                            response_sender: Some(response_sender),
                        }),
                    );
                }
            },
            NetToEmbedderMsg::WebResourceRequested(
                webview_id,
                web_resource_request,
                response_sender,
            ) => {
                if let Some(webview) =
                    webview_id.and_then(|webview_id| self.get_webview_handle(webview_id))
                {
                    let web_resource_load = WebResourceLoad::new(
                        web_resource_request,
                        response_sender,
                        self.servo_errors.sender(),
                    );
                    webview
                        .delegate()
                        .load_web_resource(webview, web_resource_load);
                } else {
                    let web_resource_load = WebResourceLoad::new(
                        web_resource_request,
                        response_sender,
                        self.servo_errors.sender(),
                    );
                    self.delegate.borrow().load_web_resource(web_resource_load);
                }
            },
            NetToEmbedderMsg::RequestAuthentication(
                webview_id,
                url,
                for_proxy,
                response_sender,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let authentication_request = AuthenticationRequest::new(
                        url.into_url(),
                        for_proxy,
                        response_sender,
                        self.servo_errors.sender(),
                    );
                    webview
                        .delegate()
                        .request_authentication(webview, authentication_request);
                }
            },
            NetToEmbedderMsg::EmbedderCookieOperationResponseWithCookies(operation_id, cookies) => {
                self.site_data_manager.handle_cookie_response(
                    operation_id,
                    CookieOperationResponse::Cookies(cookies),
                );
            },
            NetToEmbedderMsg::EmbedderCookieOperationResponse(operation_id) => {
                self.site_data_manager
                    .handle_cookie_response(operation_id, CookieOperationResponse::Done);
            },
            NetToEmbedderMsg::OutsideLink(webview_id, link) => {
                self.request_outside_link(webview_id, link);
            },
            NetToEmbedderMsg::ForgetCompiledScripts(url) => {
                let origin = url.origin().ascii_serialization().into_owned();
                servo_constellation::forget_machine_code_at_request_of(&origin);
            },
            NetToEmbedderMsg::ClearStorageForOrigin(url, is_private, done) => {
                // The origin is derived here from the net-authenticated response URL, never from a
                // value the page supplied. Clear-Site-Data "storage" is scoped per origin, so a
                // sibling subdomain's storage is left alone (unlike cookies, which are domain-wide).
                // Only the store of the window the response belongs to (private or normal) is
                // cleared, so a private sign-out never wipes normal-window data or vice versa.
                let serialization = url.origin().ascii_serialization().into_owned();
                if serialization != "null" {
                    self.site_data_manager.forget_storage(
                        &net_traits::sites::Sites::Origins(vec![serialization]),
                        is_private,
                    );
                }
                let _ = done.send(());
            },
        }
    }

    fn request_outside_link(&self, webview_id: WebViewId, link: OutsideLink) {
        if let Some(webview) = self.get_webview_handle(webview_id) {
            webview.delegate().request_outside_link(webview, link);
        }
    }

    fn handle_embedder_message(&self, message: EmbedderMsg) {
        match message {
            EmbedderMsg::Status(webview_id, status_text) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_status_text(status_text);
                }
            },
            EmbedderMsg::LinkToPrepare(webview_id, link) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let link = link.map(|(url, tells_only_origin)| (url.into_url(), tells_only_origin));
                    webview.delegate().notify_link_to_prepare(webview, link);
                }
            },
            EmbedderMsg::ChangePageTitle(webview_id, title) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_page_title(title);
                }
            },
            EmbedderMsg::MoveTo(webview_id, position) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().request_move_to(webview, position);
                }
            },
            EmbedderMsg::ResizeTo(webview_id, size) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .request_resize_to(webview, size.max(MINIMUM_WEBVIEW_SIZE));
                }
            },
            EmbedderMsg::ShowSimpleDialog(webview_id, simple_dialog) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().show_embedder_control(
                        webview,
                        EmbedderControl::SimpleDialog(simple_dialog.into()),
                    );
                }
            },
            EmbedderMsg::AllowProtocolHandlerRequest(
                webview_id,
                registration_update,
                response_sender,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let ProtocolHandlerUpdateRegistration {
                        scheme,
                        url,
                        register_or_unregister,
                    } = registration_update;
                    let protocol_handler_registration = ProtocolHandlerRegistration {
                        scheme,
                        url: url.into_url(),
                        register_or_unregister,
                    };
                    let allow_deny_request = AllowOrDenyRequest::new(
                        response_sender,
                        AllowOrDeny::Deny,
                        self.servo_errors.sender(),
                    );
                    webview.delegate().request_protocol_handler(
                        webview,
                        protocol_handler_registration,
                        allow_deny_request,
                    );
                }
            },
            EmbedderMsg::AllowUnload(webview_id, response_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let request = AllowOrDenyRequest::new(
                        response_sender,
                        AllowOrDeny::Allow,
                        self.servo_errors.sender(),
                    );
                    webview.delegate().request_unload(webview, request);
                }
            },
            EmbedderMsg::InputEventsHandled(webview_id, event_outcomes) => {
                let webview = self.get_webview_handle(webview_id);
                for InputEventOutcome {
                    id: input_event_id,
                    result,
                } in event_outcomes
                {
                    self.paint.borrow_mut().notify_input_event_handled(
                        webview_id,
                        input_event_id,
                        result,
                    );
                    if let Some(ref webview) = webview {
                        webview.delegate().notify_input_event_handled(
                            webview.clone(),
                            input_event_id,
                            result,
                        );
                    }
                }
            },
            EmbedderMsg::ClearClipboard(webview_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.clipboard_delegate().clear(webview);
                }
            },
            EmbedderMsg::GetClipboardText(webview_id, result_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .clipboard_delegate()
                        .get_text(webview, StringRequest::from(result_sender));
                }
            },
            EmbedderMsg::GetClipboardFiles(webview_id, result_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    // Drop any paths left from an earlier paste before this one is answered, so the
                    // file picker can only ever hand over the files of the paste just looked at.
                    webview.set_pasted_files(Vec::new());
                    let request = ClipboardFilesRequest::new(webview.clone(), result_sender);
                    webview.clipboard_delegate().get_files(webview, request);
                }
            },
            EmbedderMsg::GetClipboardHtml(webview_id, result_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .clipboard_delegate()
                        .get_html(webview, StringRequest::from(result_sender));
                }
            },
            EmbedderMsg::CheckSpelling(webview_id, words, answer) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().check_spelling(webview, words, answer);
                }
            },
            EmbedderMsg::SetClipboardText(webview_id, string) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.clipboard_delegate().set_text(webview, string);
                }
            },
            // The gateway has noted it.
            EmbedderMsg::BeginClipboardWrite(_) => {},
            EmbedderMsg::SetClipboard(webview_id, contents, result_sender) => {
                let request = ClipboardWriteRequest::new(contents, result_sender);
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.clipboard_delegate().set_contents(webview, request);
                }
            },
            EmbedderMsg::GetClipboardAccess(webview_id, extension, response_sender) => {
                let mut access = clipboard_access(&extension);
                // Extensions have frames in web pages, and get to know about keys and clicks from
                // the page around them. Chrome lets them write even without any.
                access.can_write |= is_active(webview_id);
                if let Err(error) = response_sender.send(access) {
                    warn!("Failed to respond to GetClipboardAccess: {error}");
                }
            },
            EmbedderMsg::Capture(webview_id, origin, wish, callback) => {
                let request = CaptureRequest::new(*wish, origin, callback);
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().request_capture(webview, request);
                }
            },
            EmbedderMsg::CaptureDevices(webview_id, origin, callback) => {
                let request = CaptureDevicesRequest::new(origin, callback);
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().request_capture_devices(webview, request);
                }
            },
            EmbedderMsg::WatchCaptureDevices(webview_id, _, callback) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().watch_capture_devices(webview, callback);
                }
            },
            EmbedderMsg::CapturePermission(webview_id, origin, kind, sender) => {
                let state = match self.get_webview_handle(webview_id) {
                    Some(webview) => webview.delegate().capture_permission(webview, origin, kind),
                    None => Some(false),
                };
                let _ = sender.send(state);
            },
            EmbedderMsg::SitePermission(webview_id, origin, feature, sender) => {
                let state = match webview_id {
                    Some(webview_id) => match self.get_webview_handle(webview_id) {
                        // Its first scripts can ask before there is news of the page itself.
                        Some(webview)
                            if webview.url().is_none_or(|url| ImmutableOrigin::new(&url) != origin) =>
                        {
                            let question = EmbedderToConstellationMessage::SitePermission(
                                webview_id, origin, feature, sender,
                            );
                            self.constellation_proxy.send(question);
                            return;
                        },
                        Some(webview) => {
                            webview.delegate().site_permission(webview, origin, feature)
                        },
                        None => Some(false),
                    },
                    None => self.delegate.borrow().site_permission(origin, feature),
                };
                let _ = sender.send(state);
            },
            EmbedderMsg::ProtectedMedia(webview_id, is_needed) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_protected_media(webview, is_needed);
                }
            },
            EmbedderMsg::SmallWindow(webview_id, id, message) => {
                let is_fine = match &message {
                    SmallWindowMessage::Picture(picture) => picture.is_fine(),
                    _ => true,
                };
                if is_fine && let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().handle_small_window(webview, id, message);
                }
            },
            EmbedderMsg::OpenCalls(webview_id, origin, orders, events) => {
                if self.get_webview_handle(webview_id).is_some() {
                    self.calls.borrow_mut().open(webview_id, origin, orders, events);
                }
            },
            EmbedderMsg::Passkey(webview_id, origin, request, callback) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let request = PasskeyRequest::new(
                        *request,
                        &origin,
                        webview.url(),
                        callback,
                        self.servo_errors.sender(),
                    );
                    if let Some(request) = request {
                        webview.delegate().request_passkey(webview, request);
                    }
                }
            },
            EmbedderMsg::CancelPasskey(webview_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().cancel_passkey(webview);
                }
            },
            EmbedderMsg::HasOwnPasskeyDevice(_, callback) => {
                // Windows may take a moment.
                std::thread::spawn(move || {
                    let _ = callback.send(sanderling_passkeys::has_own_device());
                });
            },
            EmbedderMsg::Print(webview_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_print_requested(webview);
                }
            },
            EmbedderMsg::SetCursor(webview_id, cursor) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_cursor(cursor);
                }
            },
            EmbedderMsg::SetFavicon(webview_id, image) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_favicon(image);
                }
            },
            EmbedderMsg::NotifyLoadStatusChanged(webview_id, load_status) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_load_status(load_status);
                }
            },
            EmbedderMsg::NotifyFullscreenStateChanged(webview_id, fullscreen) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .notify_fullscreen_state_changed(webview, fullscreen);
                }
            },
            EmbedderMsg::GetSelectedBluetoothDevice(webview_id, items, response_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().show_bluetooth_device_dialog(
                        webview,
                        BluetoothDeviceSelectionRequest::new(items, response_sender),
                    );
                }
            },
            EmbedderMsg::PromptPermission(webview_id, requested_feature, response_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let permission_request = PermissionRequest {
                        origin: None,
                        requested_feature,
                        allow_deny_request: AllowOrDenyRequest::new(
                            response_sender,
                            AllowOrDeny::Deny,
                            self.servo_errors.sender(),
                        ),
                    };
                    webview
                        .delegate()
                        .request_permission(webview, permission_request);
                }
            },
            EmbedderMsg::RequestPermission(webview_id, origin, requested_feature, callback) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let permission_request = PermissionRequest {
                        origin: Some(origin),
                        requested_feature,
                        allow_deny_request: AllowOrDenyRequest::new_from_callback(
                            callback,
                            AllowOrDeny::Deny,
                            self.servo_errors.sender(),
                        ),
                    };
                    webview
                        .delegate()
                        .request_permission(webview, permission_request);
                }
            },
            EmbedderMsg::RequestGeolocationPosition(webview_id, origin, options, result_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.geolocation_delegate().request_position(
                        webview.clone(),
                        PositionRequest::new(origin, result_sender, options),
                    );
                }
            },
            EmbedderMsg::StartGeolocationWatch(watch_id, origin, options, result_sender) => {
                if let Some(webview) = self.get_webview_handle(watch_id.webview_id) {
                    self.geolocation_watches
                        .borrow_mut()
                        .entry(watch_id.pipeline_id)
                        .or_default()
                        .push(watch_id.clone());
                    webview.geolocation_delegate().start_watch(
                        webview.clone(),
                        PositionWatch::new(watch_id, origin, result_sender, options),
                    );
                }
            },
            EmbedderMsg::StopGeolocationWatch(watch_id) => {
                self.stop_geolocation_watch(&watch_id);
            },
            EmbedderMsg::OnDevtoolsStarted(port, token) => match port {
                Ok(port) => self
                    .delegate
                    .borrow()
                    .notify_devtools_server_started(port, token),
                Err(()) => self
                    .delegate
                    .borrow()
                    .notify_error(ServoError::DevtoolsFailedToStart),
            },
            EmbedderMsg::RequestDevtoolsConnection(response_sender) => {
                self.delegate
                    .borrow()
                    .request_devtools_connection(AllowOrDenyRequest::new(
                        response_sender,
                        AllowOrDeny::Deny,
                        self.servo_errors.sender(),
                    ));
            },
            #[cfg(feature = "gamepad")]
            EmbedderMsg::PlayGamepadHapticEffect(
                webview_id,
                gamepad_index,
                gamepad_haptic_effect_type,
                callback,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let request = GamepadHapticEffectRequest::new(
                        gamepad_index,
                        GamepadHapticEffectRequestType::Play(gamepad_haptic_effect_type),
                        Box::new(move |success| {
                            callback
                                .send(success)
                                .expect("Could not send message via callback")
                        }),
                    );
                    webview
                        .gamepad_delegate()
                        .handle_haptic_effect_request(request);
                }
            },
            #[cfg(feature = "gamepad")]
            EmbedderMsg::StopGamepadHapticEffect(webview_id, gamepad_index, callback) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let request = GamepadHapticEffectRequest::new(
                        gamepad_index,
                        GamepadHapticEffectRequestType::Stop,
                        Box::new(move |success| {
                            callback
                                .send(success)
                                .expect("Could not send message via callback")
                        }),
                    );
                    webview
                        .gamepad_delegate()
                        .handle_haptic_effect_request(request);
                }
            },
            EmbedderMsg::ShowNotification(webview_id, notification) => match webview_id {
                Some(webview_id) => match self.get_webview_handle(webview_id) {
                    Some(webview) => webview.delegate().show_notification(webview, *notification),
                    None => {
                        let _ = notification.events.send(NotificationEvent::Refused);
                    },
                },
                None => self.delegate.borrow().show_notification(*notification),
            },
            EmbedderMsg::CloseNotification(webview_id, id) => match webview_id {
                Some(webview_id) => {
                    if let Some(webview) = self.get_webview_handle(webview_id) {
                        webview.delegate().close_notification(webview, id);
                    }
                },
                None => self.delegate.borrow().close_notification(id),
            },
            EmbedderMsg::FocusWebView(webview_id, is_for_worker) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().request_focus(webview, is_for_worker);
                }
            },
            EmbedderMsg::OpenWindowForWorker(url, origin, answer) => {
                let delegate = self.delegate.borrow();
                delegate.open_window_for_worker(url.into_url(), origin, answer);
            },
            EmbedderMsg::Push(scope, act, answer) => {
                self.delegate.borrow().push(scope.into_url(), act, answer);
            },
            EmbedderMsg::WorldMessage(webview_id, message, result_sender) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().handle_world_message(
                        webview,
                        message,
                        StringRequest::from(result_sender),
                    );
                }
            },
            EmbedderMsg::WorldDocumentClosed(webview_id, document) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .handle_world_document_closed(webview, document);
                }
            },
            EmbedderMsg::ShowConsoleApiMessage(webview_id, level, message) => {
                match webview_id.and_then(|webview_id| self.get_webview_handle(webview_id)) {
                    Some(webview) => webview
                        .delegate()
                        .show_console_message(webview, level, message),
                    None => self.delegate.borrow().show_console_message(level, message),
                }
            },
            EmbedderMsg::ShowEmbedderControl(control_id, rect, embedder_control_request) => {
                if let Some(webview) = self.get_webview_handle(control_id.webview_id) {
                    let device_rect = self
                        .paint
                        .borrow()
                        .map_pipeline_rect_to_device_rect(control_id.webview_id, rect)
                        .unwrap_or_default();
                    webview.show_embedder_control(
                        control_id,
                        device_rect.to_i32(),
                        embedder_control_request,
                    );
                }
            },
            EmbedderMsg::HideEmbedderControl(control_id) => {
                if let Some(webview) = self.get_webview_handle(control_id.webview_id) {
                    webview
                        .delegate()
                        .hide_embedder_control(webview, control_id);
                }
            },
            EmbedderMsg::GetWindowRect(webview_id, response_sender) => {
                let window_rect = || {
                    let Some(webview) = self.get_webview_handle(webview_id) else {
                        return DeviceIndependentIntRect::default();
                    };
                    let hidpi_scale_factor = webview.hidpi_scale_factor();
                    let Some(screen_geometry) = webview.delegate().screen_geometry(webview) else {
                        return DeviceIndependentIntRect::default();
                    };

                    convert_rect_to_css_pixel(screen_geometry.window_rect, hidpi_scale_factor)
                };

                if let Err(error) = response_sender.send(window_rect()) {
                    warn!("Failed to respond to GetWindowRect: {error}");
                }
            },
            EmbedderMsg::GetScreenMetrics(webview_id, response_sender) => {
                let screen_metrics = || {
                    let Some(webview) = self.get_webview_handle(webview_id) else {
                        return ScreenMetrics::default();
                    };
                    let hidpi_scale_factor = webview.hidpi_scale_factor();
                    let Some(screen_geometry) = webview.delegate().screen_geometry(webview) else {
                        return ScreenMetrics::default();
                    };

                    ScreenMetrics {
                        screen_size: convert_size_to_css_pixel(
                            screen_geometry.size,
                            hidpi_scale_factor,
                        ),
                        available_size: convert_size_to_css_pixel(
                            screen_geometry.available_size,
                            hidpi_scale_factor,
                        ),
                    }
                };
                if let Err(error) = response_sender.send(screen_metrics()) {
                    warn!("Failed to respond to GetScreenMetrics: {error}");
                }
            },
            EmbedderMsg::AccessibilityTreeUpdate(webview_id, tree_update, epoch) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.process_accessibility_tree_update(tree_update, epoch);
                }
            },
        }
    }

    fn handle_constellation_embedder_message(&self, message: ConstellationToEmbedderMsg) {
        match message {
            ConstellationToEmbedderMsg::ShutdownComplete => self.finish_shutting_down(),
            ConstellationToEmbedderMsg::AllowNavigationRequest(
                webview_id,
                pipeline_id,
                request_id,
                servo_url,
                is_top_level,
                is_plain,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    let request = NavigationRequest {
                        url: servo_url.into_url(),
                        is_top_level,
                        is_plain,
                        pipeline_id,
                        request_id,
                        constellation_proxy: self.constellation_proxy.clone(),
                        response_sent: false,
                    };
                    webview.delegate().request_navigation(webview, request);
                }
            },
            ConstellationToEmbedderMsg::AllowOpeningWebView(
                webview_id,
                url,
                has_activation,
                response_sender,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.request_create_new(url, has_activation, response_sender);
                }
            },
            ConstellationToEmbedderMsg::OutsideLink(webview_id, link) => {
                self.request_outside_link(webview_id, link);
            },
            ConstellationToEmbedderMsg::PageChanged(webview_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_page_changed(webview);
                }
            },
            ConstellationToEmbedderMsg::IsLeaving(webview_id, is_leaving) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_leaving(webview, is_leaving);
                }
            },
            ConstellationToEmbedderMsg::WebViewClosed(webview_id) => {
                self.calls.borrow_mut().close(webview_id);
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_closed(webview);
                }
            },
            ConstellationToEmbedderMsg::FinishJavaScriptEvaluation(evaluation_id, result) => {
                self.javascript_evaluator
                    .borrow_mut()
                    .finish_evaluation(evaluation_id, result);
            },
            ConstellationToEmbedderMsg::InputEventsHandled(webview_id, event_outcomes) => {
                let webview = self.get_webview_handle(webview_id);
                for InputEventOutcome {
                    id: input_event_id,
                    result,
                } in event_outcomes
                {
                    self.paint.borrow_mut().notify_input_event_handled(
                        webview_id,
                        input_event_id,
                        result,
                    );
                    if let Some(ref webview) = webview {
                        webview.delegate().notify_input_event_handled(
                            webview.clone(),
                            input_event_id,
                            result,
                        );
                    }
                }
            },
            ConstellationToEmbedderMsg::HistoryTraversalComplete(webview_id, traversal_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .notify_traversal_complete(webview.clone(), traversal_id);
                }
            },
            ConstellationToEmbedderMsg::SitePermission(
                webview_id,
                origin,
                feature,
                sender,
                is_next,
            ) => {
                let state = match self.get_webview_handle(webview_id) {
                    // All that there is to say about a page that is just beginning.
                    Some(_) if is_next => self.delegate.borrow().site_permission(origin, feature),
                    Some(webview) => webview.delegate().site_permission(webview, origin, feature),
                    None => Some(false),
                };
                let _ = sender.send(state);
            },
            ConstellationToEmbedderMsg::HistoryChanged(
                webview_id,
                pipeline_id,
                new_back_forward_list,
                current_list_index,
            ) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.set_history(pipeline_id, new_back_forward_list, current_list_index);
                }
            },
            ConstellationToEmbedderMsg::LeftPagesGone(webview_id) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview.delegate().notify_left_pages_gone(webview.clone());
                }
            },
            ConstellationToEmbedderMsg::Panic(webview_id, reason, backtrace) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .notify_crashed(webview, reason, backtrace);
                }
            },
            ConstellationToEmbedderMsg::PipelineExited(pipeline_id) => {
                let orphaned = self
                    .geolocation_watches
                    .borrow()
                    .get(&pipeline_id)
                    .cloned()
                    .unwrap_or_default();
                for watch_id in orphaned {
                    self.stop_geolocation_watch(&watch_id);
                }
            },
            ConstellationToEmbedderMsg::MediaSessionEvent(webview_id, media_session_event) => {
                if let Some(webview) = self.get_webview_handle(webview_id) {
                    webview
                        .delegate()
                        .notify_media_session_event(webview, media_session_event);
                }
            },
        }
    }
}

impl Drop for ServoInner {
    fn drop(&mut self) {
        self.constellation_proxy
            .send(EmbedderToConstellationMessage::Exit);
        self.shutdown_state.set(ShutdownState::ShuttingDown);
        while self.spin_event_loop() {
            std::thread::sleep(Duration::from_micros(500));
        }
    }
}

#[cfg(feature = "devtools")]
type DevtoolsMessage = devtools_traits::DevtoolsControlMsg;

#[cfg(not(feature = "devtools"))]
type DevtoolsMessage = ();

/// An in-process handle to a `Servo` instance. Cloning the handle does not create a new instance
/// of `Servo`.
///
/// A `Servo` instance does everything necessary to render the web, primarily orchestrating the
/// interaction between JavaScript, CSS layout, rendering, and the client window.
///
/// Clients create an event loop to pump messages between the embedding
/// application and various browser components.
#[derive(Clone)]
pub struct Servo(Rc<ServoInner>);

impl Servo {
    #[servo_tracing::instrument(name = "Servo::new", skip(builder))]
    fn new(builder: ServoBuilder) -> Self {
        // Global configuration options, parsed from the command line.
        #[cfg_attr(not(feature = "multiprocess"), allow(unused_mut))]
        let mut opts = builder.opts.map(|opts| *opts).unwrap_or_default();
        #[cfg(feature = "multiprocess")]
        if std::env::var_os(servo_constellation::CONTENT_PROGRAM).is_some() {
            opts.multiprocess = true;
        }
        opts::initialize_options(opts);
        let opts = opts::get();

        // Set the preferences globally.
        // TODO: It would be better to make these private to a particular Servo instance.
        let preferences = builder.preferences.map(|opts| *opts);
        servo_config::prefs::set(preferences.unwrap_or_default());

        raise_file_handle_limit();

        use std::sync::atomic::Ordering;

        style::context::DEFAULT_DISABLE_STYLE_SHARING_CACHE.store(
            !pref!(layout_style_sharing_cache_enabled),
            Ordering::Relaxed,
        );
        style::context::DEFAULT_DUMP_STYLE_STATISTICS.store(
            opts.debug
                .is_enabled(DiagnosticsLoggingOption::StyleStatistics),
            Ordering::Relaxed,
        );

        if !opts.multiprocess {
            media_platform::init();
        }

        // Reserving a namespace to create WebViewId.
        PipelineNamespace::install(EMBEDDER_PIPELINE_NAMESPACE_ID);

        // Get both endpoints of a special channel for communication between
        // the client window and `Paint`. This channel is unique because
        // messages to client may need to pump a platform-specific event loop
        // to deliver the message.
        let event_loop_waker = builder.event_loop_waker;
        let (paint_proxy, paint_receiver) = create_paint_channel(event_loop_waker.clone());
        let (constellation_proxy, embedder_to_constellation_receiver) = ConstellationProxy::new();
        let (embedder_proxy, embedder_receiver) = create_embedder_channel(event_loop_waker.clone());
        let (net_embedder_proxy, net_embedder_receiver) =
            create_generic_embedder_channel::<NetToEmbedderMsg>(event_loop_waker.clone());
        let (constellation_embedder_proxy, constellation_embedder_receiver) =
            create_generic_embedder_channel::<ConstellationToEmbedderMsg>(event_loop_waker.clone());
        let time_profiler_chan = profile_time::Profiler::create(
            &opts.time_profiling,
            opts.time_profiler_trace_path.clone(),
        );
        let mem_profiler_chan = profile_mem::Profiler::create();

        let mut devtools_sender: Option<Sender<DevtoolsMessage>> = None;
        #[cfg(feature = "devtools")]
        if pref!(devtools_server_enabled) {
            devtools_sender = Some(devtools::start_server(
                embedder_proxy.clone(),
                mem_profiler_chan.clone(),
            ))
        }

        // Important that this call is done in a single-threaded fashion, we
        // can't defer it after `create_constellation` has started.
        let js_engine_setup = if !opts.multiprocess {
            Some(script::init())
        } else {
            None
        };

        // Create the constellation, which maintains the engine pipelines, including script and
        // layout, as well as the navigation context.
        let mut protocols = ProtocolRegistry::with_internal_protocols();
        protocols.merge(builder.protocol_registry);

        // The `Paint` coordinates with the client window to create the final
        // rendered page and display it somewhere.
        let shutdown_state = Rc::new(Cell::new(ShutdownState::NotShuttingDown));
        let paint = Paint::new(InitialPaintState {
            paint_proxy: paint_proxy.clone(),
            receiver: paint_receiver,
            embedder_to_constellation_sender: constellation_proxy.sender(),
            time_profiler_chan: time_profiler_chan.clone(),
            mem_profiler_chan: mem_profiler_chan.clone(),
            shutdown_state: shutdown_state.clone(),
            event_loop_waker: event_loop_waker.clone(),
            #[cfg(feature = "webgl")]
            start_webgl: opts.multiprocess.then_some(servo_constellation::start_graphics as _),
            // Not tried yet with real graphics cards.
            #[cfg(feature = "webgl")]
            start_drawing: (opts.multiprocess &&
                std::env::var_os("SANDERLING_DRAW_APART").is_some_and(|value| value == "1"))
            .then_some(servo_constellation::start_drawing as _),
        });

        let protocols = Arc::new(protocols);
        let (public_resource_threads, private_resource_threads, async_runtime) =
            new_resource_threads(
                devtools_sender.clone(),
                time_profiler_chan.clone(),
                mem_profiler_chan.clone(),
                net_embedder_proxy,
                opts.config_dir.clone(),
                opts.certificate_path.clone(),
                opts.ignore_certificate_errors,
                protocols.clone(),
                #[cfg(feature = "multiprocess")]
                opts.multiprocess.then_some(servo_constellation::start_network as _),
                #[cfg(not(feature = "multiprocess"))]
                None,
            );

        let (private_storage_threads, public_storage_threads) = new_storage_threads(
            mem_profiler_chan.clone(),
            opts.config_dir.clone(),
            opts.temporary_storage,
        );

        create_constellation(
            embedder_to_constellation_receiver,
            &paint.borrow(),
            embedder_proxy,
            constellation_embedder_proxy,
            paint_proxy,
            time_profiler_chan,
            mem_profiler_chan,
            #[cfg(feature = "devtools")]
            devtools_sender,
            protocols,
            public_resource_threads.clone(),
            private_resource_threads.clone(),
            async_runtime,
            public_storage_threads.clone(),
            private_storage_threads.clone(),
        );

        net::connector::prewarm_tls();

        #[cfg(feature = "multiprocess")]
        if opts::get().multiprocess {
            prefs::add_observer(Box::new(constellation_proxy.clone()));
        }

        Servo(Rc::new(ServoInner {
            delegate: RefCell::new(Rc::new(DefaultServoDelegate)),
            paint,
            network_manager: Rc::new(RefCell::new(NetworkManager::new(
                public_resource_threads.clone(),
                private_resource_threads.clone(),
                constellation_proxy.clone(),
            ))),
            site_data_manager: SiteDataManager::new(
                public_resource_threads,
                private_resource_threads,
                public_storage_threads,
                private_storage_threads,
            ),
            javascript_evaluator: Rc::new(RefCell::new(JavaScriptEvaluator::new(
                constellation_proxy.clone(),
            ))),
            constellation_proxy,
            embedder_receiver,
            net_embedder_receiver,
            constellation_embedder_receiver,
            shutdown_state,
            webviews: Default::default(),
            servo_errors: ServoErrorChannel::default(),
            _js_engine_setup: js_engine_setup,
            pending_handled_input_events: Default::default(),
            pending_scroll_bar_visits: Default::default(),
            event_loop_waker,
            geolocation_watches: Default::default(),
            calls: Default::default(),
        }))
    }

    pub fn delegate(&self) -> Rc<dyn ServoDelegate> {
        self.0.delegate.borrow().clone()
    }

    pub fn set_delegate(&self, delegate: Rc<dyn ServoDelegate>) {
        *self.0.delegate.borrow_mut() = delegate;
    }

    /// **EXPERIMENTAL:** Intialize GL accelerated media playback. This currently only works on a limited number
    /// of platforms. This should be run *before* creating [`Servo`] and its first [`WebView`].
    pub fn initialize_gl_accelerated_media(display: NativeDisplay, api: GlApi, context: GlContext) {
        WindowGLContext::initialize(display, api, context)
    }

    /// Spin the Servo event loop, which:
    ///
    ///   - Performs updates in `Paint`, such as queued pinch zoom events
    ///   - Runs delegate methods on all `WebView`s and `Servo` itself
    ///   - Maybe update the rendered `Paint` output, but *without* swapping buffers.
    pub fn spin_event_loop(&self) {
        self.0.spin_event_loop();
    }

    pub fn setup_logging(&self) {
        let constellation_chan = self.0.constellation_proxy.sender();
        let env = env_logger::Env::default();
        let env_logger = EnvLoggerBuilder::from_env(env).build();
        let con_logger = FromEmbedderLogger::new(constellation_chan);

        let filter = max(env_logger.filter(), con_logger.filter());
        let logger = BothLogger(env_logger, con_logger);

        log::set_boxed_logger(Box::new(logger)).expect("Failed to set logger.");
        log::set_max_level(filter);
    }

    /// Added for Sanderling: gets ready for pages in this context, so that the first one shows
    /// sooner. Costs nothing if that has been done.
    pub fn prepare_rendering_context(&self, rendering_context: Rc<dyn RenderingContext>) {
        self.paint_mut().prepare_rendering_context(rendering_context);
    }

    /// Added for Sanderling: undoes [`Self::prepare_rendering_context`] if there is no page in this
    /// context. Otherwise, that happens when the last one goes.
    pub fn forget_rendering_context(&self, rendering_context: Rc<dyn RenderingContext>) {
        self.paint_mut().forget_rendering_context(&rendering_context);
    }

    /// Changed for Sanderling: gives back memory that is only kept to paint faster. Good for a
    /// moment after a page has gone, but not while the visible page moves.
    pub fn release_memory(&self) {
        self.paint().release_memory();
    }

    /// Added for Sanderling: gives back the memory that is only needed while a page draws something
    /// new. For when the visible page has come to rest. What it shows stays, and is painted once
    /// more.
    pub fn release_render_targets(&self) {
        self.paint().release_render_targets();
    }

    /// Added for Sanderling: how long pages that were left stay in memory for going back. After
    /// that they are loaded again, except those where the user has typed something. If this is
    /// never called, only `session_history_max_length` decides.
    pub fn keep_left_pages_for(&self, time: Duration) {
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::KeepLeftPagesFor(time));
    }

    /// Added for Sanderling: says which of Alt, Ctrl, Shift and the Windows key are down, for the
    /// mouse events of all pages. Pages hear only of the keys that go up or down in this window.
    pub fn set_held_modifiers(&self, modifiers: crate::Modifiers) {
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::SetHeldModifiers(modifiers));
    }

    pub fn create_memory_report(&self, snd: GenericCallback<MemoryReportResult>) {
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::CreateMemoryReport(snd));
    }

    /// Added for Sanderling: asks which processes there are, and whose pages they have. The answer
    /// comes later.
    pub fn list_processes(&self) -> std::sync::mpsc::Receiver<Vec<ProcessUse>> {
        let (sender, processes) = std::sync::mpsc::channel();
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::ListProcesses(sender));
        processes
    }

    pub fn execute_webdriver_command(&self, command: WebDriverCommandMsg) {
        // Sanderling: not through the page. WebDriver sees the cookies for the network too.
        let cookies = self.site_data_manager();
        match command {
            WebDriverCommandMsg::IsDrawn(webview, pipeline, epoch, sender) => {
                let _ = sender.send(self.0.paint.borrow().has_drawn(webview, pipeline, epoch));
            },
            WebDriverCommandMsg::GetCookies(url, sender) => {
                let _ = sender.send(cookies.cookies_for_url(url, net_traits::CookieSource::HTTP));
            },
            WebDriverCommandMsg::SetCookie(url, cookie, sender) => {
                let done = move || drop(sender.send(()));
                cookies.set_cookie_for_url(url, cookie, Some(Box::new(done)));
            },
            WebDriverCommandMsg::DeleteCookies(url, name, sender) => {
                cookies.delete_cookies_for_url(url, name);
                let _ = sender.send(());
            },
            command => self
                .0
                .constellation_proxy
                .send(EmbedderToConstellationMessage::WebDriverCommand(command)),
        }
    }

    pub fn set_preference(&self, name: &str, value: PrefValue) {
        let mut preferences = prefs::get().clone();
        preferences.set_value(name, value);
        prefs::set(preferences);
    }

    /// Sanderling: call this when [`WebViewDelegate::check_spelling`] would give other answers than
    /// before. Pages then ask again.
    pub fn spelling_changed(&self) {
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::SpellingChanged);
    }

    /// Sanderling: chooses whether sites are told with Global Privacy Control that the user's data must
    /// be neither sold nor shared. Pages that are open stay as they are until they are loaded again.
    pub fn turn_privacy_control(&self, is_on: bool) {
        page_policies::turn_privacy_control(is_on);
        self.0
            .constellation_proxy
            .send(EmbedderToConstellationMessage::PrivacyControlTurned);
    }

    /// Sanderling: whether pages of this origin in this tab, or in a frame of it, use a camera or a
    /// microphone now. Only then calls (WebRTC) tell them the addresses of this computer in the
    /// local network. Otherwise there are names in place of them.
    pub fn set_capturing(&self, webview: WebViewId, origin: &ImmutableOrigin, is_capturing: bool) {
        self.0.calls.borrow_mut().set_capturing(webview, origin, is_capturing);
    }

    /// Sanderling: whether this tab, or a frame of it, is in a call (WebRTC) and hears from the
    /// other side. That can be without any sound or picture.
    pub fn is_in_call(&self, webview: WebViewId) -> bool {
        self.0.calls.borrow().is_in_call(webview)
    }

    pub fn network_manager<'a>(&'a self) -> Ref<'a, NetworkManager> {
        self.0.network_manager.borrow()
    }

    pub fn site_data_manager(&self) -> &SiteDataManager {
        &self.0.site_data_manager
    }

    /// When an [`ActionRequest`] is received from AccessKit, forward it to the appropriate document
    /// to fulfill the action in the request.
    ///
    /// For example, if an AccessKit adapter sends a request for an [`accesskit::Action::Click`]
    /// with a particular [`accesskit::TreeId`] and [`accesskit::NodeId`], determine which document
    /// contains the tree matching the [`accesskit::TreeId`] and forward the [`ActionRequest`]
    /// there, so that it can find the appropriate node to take the click action on.
    pub fn forward_accessibility_action(&self, action_request: ActionRequest) {
        self.0.constellation_proxy.send(
            EmbedderToConstellationMessage::ForwardAccessibilityAction(action_request),
        );
    }

    pub(crate) fn paint<'a>(&'a self) -> Ref<'a, Paint> {
        self.0.paint.borrow()
    }

    pub(crate) fn paint_mut<'a>(&'a self) -> RefMut<'a, Paint> {
        self.0.paint.borrow_mut()
    }

    pub(crate) fn event_loop_waker(&self) -> &dyn EventLoopWaker {
        &*self.0.event_loop_waker
    }

    pub(crate) fn webviews_mut<'a>(
        &'a self,
    ) -> RefMut<'a, FxHashMap<WebViewId, Weak<RefCell<WebViewInner>>>> {
        self.0.webviews.borrow_mut()
    }

    pub(crate) fn constellation_proxy(&self) -> &ConstellationProxy {
        &self.0.constellation_proxy
    }

    pub(crate) fn javascript_evaluator_mut<'a>(&'a self) -> RefMut<'a, JavaScriptEvaluator> {
        self.0.javascript_evaluator.borrow_mut()
    }

    pub(crate) fn add_pending_scroll_bar_visit(&self, webview_id: WebViewId, is_on_bar: bool) {
        self.0
            .pending_scroll_bar_visits
            .borrow_mut()
            .push((webview_id, is_on_bar));
        self.0.event_loop_waker.wake();
    }

    pub(crate) fn add_pending_handled_input_event(&self, residue_event: PendingHandledInputEvent) {
        self.0
            .pending_handled_input_events
            .borrow_mut()
            .push(residue_event);
    }

    #[cfg(feature = "webxr")]
    /// Registers a [`WebXrRegistry`]
    pub fn register_webxr_registry(&self, registry: Box<dyn WebXrRegistry>) {
        self.0.paint.borrow().register_webxr_registry(registry);
    }
}

fn create_embedder_channel(
    event_loop_waker: Box<dyn EventLoopWaker>,
) -> (EmbedderProxy, Receiver<EmbedderMsg>) {
    let (sender, receiver) = unbounded();
    (
        EmbedderProxy {
            sender,
            event_loop_waker,
        },
        receiver,
    )
}

fn create_generic_embedder_channel<T>(
    event_loop_waker: Box<dyn EventLoopWaker>,
) -> (GenericEmbedderProxy<T>, Receiver<T>) {
    let (sender, receiver) = unbounded();
    (
        GenericEmbedderProxy {
            sender,
            event_loop_waker,
        },
        receiver,
    )
}

fn create_paint_channel(
    event_loop_waker: Box<dyn EventLoopWaker>,
) -> (PaintProxy, RoutedReceiver<PaintMessage>) {
    let (sender, receiver) = unbounded();
    let sender_clone = sender.clone();
    let event_loop_waker_clone = event_loop_waker.clone();
    // This callback is equivalent to `PaintProxy::send`
    let result_callback = move |msg: Result<PaintMessage, SendError>| {
        if let Err(err) = sender_clone.send(msg) {
            warn!("Failed to send response ({:?}).", err);
        }
        event_loop_waker_clone.wake();
    };

    let generic_callback =
        GenericCallback::new(result_callback).expect("Failed to create callback");
    let cross_process_paint_api = CrossProcessPaintApi::new(generic_callback);
    let paint_proxy = PaintProxy {
        sender,
        cross_process_paint_api,
        event_loop_waker,
    };

    (paint_proxy, receiver)
}

#[expect(clippy::too_many_arguments)]
fn create_constellation(
    embedder_to_constellation_receiver: Receiver<EmbedderToConstellationMessage>,
    paint: &Paint,
    embedder_proxy: EmbedderProxy,
    constellation_to_embedder_proxy: GenericEmbedderProxy<ConstellationToEmbedderMsg>,
    paint_proxy: PaintProxy,
    time_profiler_chan: time::ProfilerChan,
    mem_profiler_chan: mem::ProfilerChan,
    #[cfg(feature = "devtools")] devtools_sender: Option<
        Sender<devtools_traits::DevtoolsControlMsg>,
    >,
    protocols: Arc<ProtocolRegistry>,
    public_resource_threads: ResourceThreads,
    private_resource_threads: ResourceThreads,
    async_runtime: Box<dyn net_traits::AsyncRuntime>,
    public_storage_threads: StorageThreads,
    private_storage_threads: StorageThreads,
) {
    // Global configuration options, parsed from the command line.
    let opts = opts::get();

    #[cfg(feature = "bluetooth")]
    let bluetooth_thread: GenericSender<BluetoothRequest> =
        BluetoothThreadFactory::new(embedder_proxy.clone());

    let privileged_urls = protocols.privileged_urls();

    // Sanderling: Paint has to hear of a font before it hears of a page that uses it. Otherwise the
    // first letters in that font never appear.
    let system_font_service = SystemFontServiceProxy::new(&SystemFontService::spawn(
        paint_proxy.in_process_paint_api(),
        mem_profiler_chan.clone(),
    ));

    let initial_state = InitialConstellationState {
        paint_proxy,
        embedder_proxy,
        constellation_to_embedder_proxy,
        #[cfg(feature = "devtools")]
        devtools_sender,
        #[cfg(feature = "bluetooth")]
        bluetooth_thread,
        system_font_service,
        public_resource_threads,
        private_resource_threads,
        public_storage_threads,
        private_storage_threads,
        time_profiler_chan,
        mem_profiler_chan,
        #[cfg(feature = "webxr")]
        webxr_registry: Some(paint.webxr_main_thread_registry()),
        #[cfg(not(feature = "webxr"))]
        webxr_registry: None,
        #[cfg(feature = "webgl")]
        webgl_threads: Some(paint.webgl_threads()),
        webrender_external_image_id_manager: paint.webrender_external_image_id_manager(),
        #[cfg(feature = "webgpu")]
        canvas_fronts: paint.canvas_fronts(),
        async_runtime,
        privileged_urls,
        wake_lock_provider: Box::new(Screen),
    };

    let layout_factory = Arc::new(LayoutFactoryImpl());

    Constellation::<script::ScriptThread>::start(
        embedder_to_constellation_receiver,
        initial_state,
        layout_factory,
        opts.random_pipeline_closure_probability,
        opts.random_pipeline_closure_seed,
        opts.hard_fail,
    );
}

// A logger that logs to two downstream loggers.
// This should probably be in the log crate.
struct BothLogger<Log1, Log2>(Log1, Log2);

impl<Log1, Log2> Log for BothLogger<Log1, Log2>
where
    Log1: Log,
    Log2: Log,
{
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.0.enabled(metadata) || self.1.enabled(metadata)
    }

    fn log(&self, record: &Record) {
        self.0.log(record);
        self.1.log(record);
    }

    fn flush(&self) {
        self.0.flush();
        self.1.flush();
    }
}

#[cfg(feature = "multiprocess")]
fn set_logger(script_to_constellation_sender: ScriptToConstellationSender) {
    let con_logger = FromScriptLogger::new(script_to_constellation_sender);
    let env = env_logger::Env::default();
    let env_logger = EnvLoggerBuilder::from_env(env).build();

    let filter = max(env_logger.filter(), con_logger.filter());
    let logger = BothLogger(env_logger, con_logger);

    log::set_boxed_logger(Box::new(logger)).expect("Failed to set logger.");
    log::set_max_level(filter);
}

/// Sanderling: ends this process when the browser is gone, also when it crashed or was killed. The
/// threads of pages would wait forever for it. On Windows the system sees to it.
#[cfg(all(feature = "multiprocess", unix))]
fn end_with_browser(browser: GenericReceiver<()>) {
    let wait = move || {
        let _ = browser.recv();
        // SAFETY: this only ends the process. Unlike `std::process::exit` it runs nothing before,
        // which the other threads could disturb.
        unsafe { libc::_exit(0) }
    };
    std::thread::Builder::new()
        .name("BrowserWatch".to_owned())
        .spawn(wait)
        .expect("Could not start a thread");
}

/// Bump up our number of file descriptors to save us from impending doom caused by an onslaught of
/// iframes.
///
/// Sanderling: this was in the script crate, which the browser does not start when pages have
/// processes of their own, and which those start too late: in the sandbox. Every request, picture
/// and channel of a page needs some, and most systems allow only 1024.
#[cfg(unix)]
fn raise_file_handle_limit() {
    // All tabs share those of the browser. macOS refuses more than about 10,000.
    const MAX_FILE_LIMIT: libc::rlim_t = if cfg!(target_os = "linux") { 65_536 } else { 8192 };

    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the pointer is to a structure of the right type.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        warn!("Failed to get file count limit");
        return;
    }
    let wanted = limit.rlim_max.min(MAX_FILE_LIMIT);
    if limit.rlim_cur >= wanted {
        return;
    }
    limit.rlim_cur = wanted;
    // SAFETY: as above.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        warn!("Failed to set file count limit");
    }
}

#[cfg(not(unix))]
fn raise_file_handle_limit() {}

/// Sanderling: from here on, this process has nothing but its channels to the browser. It has not
/// been told anything about a page yet.
#[cfg(all(feature = "multiprocess", any(target_os = "linux", target_os = "macos")))]
fn lock_in(work: Work) -> std::io::Result<()> {
    use sanderling_sandbox::Kind;

    match work {
        Work::Pages => {},
        Work::Decoding => {
            sanderling_media::prepare_decoders();
            // The driver of the graphics card is only started once it can no longer reach files of
            // the user.
            #[cfg(target_os = "linux")]
            if sanderling_media::hardware_decoding() {
                sanderling_sandbox::confine_to_drivers()?;
                if sanderling_media::prepare_card() {
                    return sanderling_sandbox::confine(Kind::DecodersOnCard);
                }
            }
            return sanderling_sandbox::confine(Kind::Decoders);
        },
        Work::Graphics => return sanderling_sandbox::confine(Kind::Graphics),
        Work::Drawing => return sanderling_sandbox::confine(Kind::Drawing),
        Work::Network => return sanderling_sandbox::confine(Kind::Network),
    }

    // These look at files of the system, once.
    #[cfg(target_os = "linux")]
    {
        servo_base::threadboost::prepare();
        let _ = servo_allocator::process_memory();
    }
    sanderling_sandbox::confine(Kind::Pages)
}

/// Content process entry point.
#[cfg(feature = "multiprocess")]
///
/// Sanderling: `last_error` says what is known about the last panic of the thread that calls it. The
/// browser gets that with the news that a page has crashed.
pub fn run_content_process(token: String, last_error: fn() -> Option<String>) {
    run_process(token, last_error, Work::Pages);
}

/// Sanderling: the same for a process that decodes films and sound, and has no pages. It is started
/// with [`DECODER_PROCESS`].
#[cfg(feature = "multiprocess")]
pub fn run_decoder_process(token: String, last_error: fn() -> Option<String>) {
    // What a page sends is not to be trusted here either.
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    run_process(token, last_error, Work::Decoding);
}

/// Sanderling: the same for the process that has WebGL, and those that have WebGPU. They are started
/// with [`GRAPHICS_PROCESS`].
#[cfg(feature = "multiprocess")]
pub fn run_graphics_process(token: String, last_error: fn() -> Option<String>) {
    // What a page sends is not to be trusted here either.
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    run_process(token, last_error, Work::Graphics);
}

/// Sanderling: the same for a process that draws whole pages. It is started with
/// [`DRAWING_PROCESS`].
#[cfg(feature = "multiprocess")]
pub fn run_drawing_process(token: String, last_error: fn() -> Option<String>) {
    // What a page sends is not to be trusted here either.
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    run_process(token, last_error, Work::Drawing);
}

/// Sanderling: the same for the process that reads what servers send. It is started with
/// [`NETWORK_PROCESS`].
#[cfg(feature = "multiprocess")]
pub fn run_network_process(token: String, last_error: fn() -> Option<String>) {
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    run_process(token, last_error, Work::Network);
}

/// Sanderling: what a process of the browser is for.
#[cfg(feature = "multiprocess")]
#[derive(Clone, Copy)]
enum Work {
    Pages,
    Decoding,
    Graphics,
    Drawing,
    Network,
}

#[cfg(feature = "multiprocess")]
fn run_process(token: String, last_error: fn() -> Option<String>, work: Work) {
    // SAFETY: nothing has run in this process yet.
    #[cfg(target_os = "linux")]
    unsafe { sanderling_sandbox::close_inherited() }.expect("Could not close files");
    embedder_traits::page_errors::describe_with(last_error);
    #[cfg(target_os = "windows")]
    let unprivileged_content_receiver: ipc::IpcReceiver<UnprivilegedContent> = {
        let content_end: usize = token.parse().expect("The browser passes a number");
        // SAFETY: the browser has made this handle for us, and nothing else knows its number.
        unsafe { ipc::join_browser(content_end as *mut _) }.unwrap()
    };
    #[cfg(not(target_os = "windows"))]
    let (unprivileged_content_sender, unprivileged_content_receiver) =
        ipc::channel::<UnprivilegedContent>().unwrap();
    #[cfg(not(target_os = "windows"))]
    let connection_bootstrap: IpcSender<Result<IpcSender<UnprivilegedContent>, String>> =
        IpcSender::connect(token).unwrap();
    // The sandbox refuses this.
    raise_file_handle_limit();
    // The browser gives nothing to a process that is not locked in, and says why no page opens.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Err(error) = lock_in(work) {
        connection_bootstrap.send(Err(error.to_string())).unwrap();
        return;
    }
    #[cfg(not(target_os = "windows"))]
    connection_bootstrap
        .send(Ok(unprivileged_content_sender))
        .unwrap();

    let unprivileged_content = unprivileged_content_receiver.recv().unwrap();
    opts::initialize_options(unprivileged_content.opts());
    prefs::set(unprivileged_content.prefs().clone());

    // Pages pass what they log on to the browser as well, see `set_logger`.
    if !matches!(work, Work::Pages) {
        let _ = EnvLoggerBuilder::from_env(env_logger::Env::default())
            .write_style(env_logger::WriteStyle::Never)
            .try_init();
    }

    let unprivileged_content = match unprivileged_content {
        UnprivilegedContent::Decoders(content) => {
            return sanderling_media::serve_decoders(content.jobs);
        },
        #[cfg(feature = "webgl")]
        UnprivilegedContent::Graphics(content) => return webgl::apart::serve(content.content),
        #[cfg(feature = "webgl")]
        UnprivilegedContent::Drawing(content) => return paint::apart::serve(content.content),
        UnprivilegedContent::Network(content) => return net::apart::serve(content.content),
        #[cfg(feature = "webgpu")]
        UnprivilegedContent::WebGpu(content) => return webgpu::apart::serve(content.content),
        other => other,
    };

    // Enter the sandbox if necessary.
    if opts::get().sandbox {
        create_sandbox();
    }

    let _js_engine_setup = script::init();

    match unprivileged_content {
        UnprivilegedContent::ScriptEventLoop(new_event_loop_info) => {
            new_event_loop_info.style_settings.apply();
            embedder_traits::IS_AUTOMATED.store(
                new_event_loop_info.is_automated,
                std::sync::atomic::Ordering::Relaxed,
            );
            embedder_traits::REDUCES_MOTION.store(
                new_event_loop_info.reduces_motion,
                std::sync::atomic::Ordering::Relaxed,
            );
            embedder_traits::TOUCH_POINTS.store(
                new_event_loop_info.touch_points,
                std::sync::atomic::Ordering::Relaxed,
            );
            embedder_traits::HAS_PUSH.store(
                new_event_loop_info.has_push,
                std::sync::atomic::Ordering::Relaxed,
            );
            embedder_traits::SKIPS_ANIMATIONS.store(
                new_event_loop_info.skips_animations,
                std::sync::atomic::Ordering::Relaxed,
            );
            media_platform::init();
            if let Some(host) = &new_event_loop_info.media_host {
                sanderling_media::use_host(host.clone());
            }

            // Sanderling: a process in a sandbox cannot open the files of fonts. On macOS, only those
            // in unusual folders.
            if cfg!(any(
                target_os = "windows",
                target_os = "linux",
                target_os = "macos"
            )) || opts::get().sandbox {
                fonts::local_fonts::get_from(
                    new_event_loop_info
                        .initial_script_state
                        .system_font_service
                        .clone(),
                );
            }

            let paint_api = new_event_loop_info
                .initial_script_state
                .cross_process_paint_api
                .clone();
            embedder_traits::painter_notes::send_with(move |note| paint_api.send_note(note));

            set_logger(
                new_event_loop_info
                    .initial_script_state
                    .script_to_constellation_sender
                    .clone(),
            );

            register_system_memory_reporter_for_event_loop(&new_event_loop_info);

            #[cfg(unix)]
            end_with_browser(new_event_loop_info.browser_receiver);

            if let Some(connection) = new_event_loop_info.page_filter {
                embedder_traits::remote_page_filter::use_connection(connection);
            }

            let (background_hang_monitor_register, background_hang_monitor_join_handle) =
                HangMonitorRegister::init(
                    new_event_loop_info.bhm_to_constellation_sender.clone(),
                    new_event_loop_info.constellation_to_bhm_receiver,
                    opts::get().background_hang_monitor,
                );

            let layout_factory = Arc::new(LayoutFactoryImpl());
            let script_join_handle = script::ScriptThread::create(
                new_event_loop_info.initial_script_state,
                layout_factory,
                Arc::new(ImageCacheFactoryImpl::new(
                    new_event_loop_info.broken_image_icon_data,
                )),
                background_hang_monitor_register,
            );

            script_join_handle
                .join()
                .expect("Failed to join on the script thread.");
            background_hang_monitor_join_handle
                .join()
                .expect("Failed to join on the BHM background thread.");

            StyleThreadPool::shutdown();

            // Shut down the `FetchThread` if it had been started in the course of execution.
            FetchThread::exit();
        },
        // Done above.
        _ => {},
    }
}

#[cfg(all(
    feature = "multiprocess",
    not(target_os = "windows"),
    not(target_os = "ios"),
    not(target_os = "android"),
    not(target_arch = "arm"),
    not(target_arch = "aarch64"),
    not(target_arch = "riscv32"),
    not(target_arch = "riscv64"),
    not(target_env = "ohos"),
))]
fn create_sandbox() {
    ChildSandbox::new(content_process_sandbox_profile())
        .activate()
        .expect("Failed to activate sandbox!");
}

#[cfg(any(
    target_os = "windows",
    target_os = "ios",
    target_os = "android",
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "riscv32",
    target_arch = "riscv64",
    target_env = "ohos",
))]
fn create_sandbox() {
    panic!("Sandboxing is not supported on Windows, iOS, ARM, RISC-V targets and android.");
}

struct DefaultEventLoopWaker;

impl EventLoopWaker for DefaultEventLoopWaker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(DefaultEventLoopWaker)
    }

    fn wake(&self) {}
}

/// Builder for [`Servo`].
pub struct ServoBuilder {
    opts: Option<Box<Opts>>,
    preferences: Option<Box<Preferences>>,
    event_loop_waker: Box<dyn EventLoopWaker>,
    protocol_registry: ProtocolRegistry,
}

impl Default for ServoBuilder {
    fn default() -> Self {
        Self {
            opts: Default::default(),
            preferences: Default::default(),
            event_loop_waker: Box::new(DefaultEventLoopWaker),
            protocol_registry: Default::default(),
        }
    }
}

impl ServoBuilder {
    pub fn build(self) -> Servo {
        Servo::new(self)
    }

    pub fn opts(mut self, opts: Opts) -> Self {
        self.opts = Some(Box::new(opts));
        self
    }

    pub fn preferences(mut self, preferences: Preferences) -> Self {
        self.preferences = Some(Box::new(preferences));
        self
    }

    pub fn event_loop_waker(mut self, event_loop_waker: Box<dyn EventLoopWaker>) -> Self {
        self.event_loop_waker = event_loop_waker;
        self
    }

    pub fn protocol_registry(mut self, protocol_registry: ProtocolRegistry) -> Self {
        self.protocol_registry = protocol_registry;
        self
    }
}

#[cfg(feature = "multiprocess")]
fn register_system_memory_reporter_for_event_loop(
    new_event_loop_info: &NewScriptEventLoopProcessInfo,
) {
    // Register the system memory reporter, which will run on its own thread. It never needs to
    // be unregistered, because as long as the memory profiler is running the system memory
    // reporter can make measurements.
    let callback = GenericCallback::new(|message| {
        if let Ok(request) = message {
            profile::system_reporter::collect_reports(request);
        }
    })
    .expect("Could not create memory reporter callback");
    new_event_loop_info
        .initial_script_state
        .memory_profiler_sender
        .send(ProfilerMsg::RegisterReporter(
            format!("system-content-{}", std::process::id()),
            Reporter(callback),
        ));
}

/// Added for Sanderling: called with whether the screen has to stay on, as somebody watches a film
/// or is in a call. Servo's own way asks nobody, and neither does a browser that agents drive.
pub static KEEP_SCREEN_ON: std::sync::OnceLock<fn(bool)> = std::sync::OnceLock::new();

struct Screen;

impl embedder_traits::WakeLockDelegate for Screen {
    fn acquire(&self, _: embedder_traits::WakeLockType) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(keep) = KEEP_SCREEN_ON.get() {
            keep(true);
        }
        Ok(())
    }

    fn release(&self, _: embedder_traits::WakeLockType) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(keep) = KEEP_SCREEN_ON.get() {
            keep(false);
        }
        Ok(())
    }
}
