/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The `Constellation`, Servo's Grand Central Station
//!
//! The constellation tracks all information kept globally by the
//! browser engine, which includes:
//!
//! * The set of all `EventLoop` objects. Each event loop is
//!   the constellation's view of a script thread. The constellation
//!   interacts with a script thread by message-passing.
//!
//! * The set of all `Pipeline` objects.  Each pipeline gives the
//!   constellation's view of a `Window`, with its script thread and
//!   layout.  Pipelines may share script threads.
//!
//! * The set of all `BrowsingContext` objects. Each browsing context
//!   gives the constellation's view of a `WindowProxy`.
//!   Each browsing context stores an independent
//!   session history, created by navigation. The session
//!   history can be traversed, for example by the back and forwards UI,
//!   so each session history maintains a list of past and future pipelines,
//!   as well as the current active pipeline.
//!
//! There are two kinds of browsing context: top-level ones (for
//! example tabs in a browser UI), and nested ones (typically caused
//! by `iframe` elements). Browsing contexts have a hierarchy
//! (typically caused by `iframe`s containing `iframe`s), giving rise
//! to a forest whose roots are top-level browsing context.  The logical
//! relationship between these types is:
//!
//! ```text
//! +------------+                      +------------+                 +---------+
//! |  Browsing  | ------parent?------> |  Pipeline  | --event_loop--> |  Event  |
//! |  Context   | ------current------> |            |                 |  Loop   |
//! |            | ------prev*--------> |            | <---pipeline*-- |         |
//! |            | ------next*--------> |            |                 +---------+
//! |            |                      |            |
//! |            | <-top_level--------- |            |
//! |            | <-browsing_context-- |            |
//! +------------+                      +------------+
//! ```
//
//! The constellation also maintains channels to other parts of Servo, including:
//!
//! * The script thread.
//! * The `Paint` subsystem, which runs in the same thread as the `Servo` instance.
//! * The font cache, image cache, and resource manager, which load
//!   and cache shared fonts, images, or other resources.
//! * The service worker manager.
//! * The devtools and webdriver servers.
//!
//! The constellation passes messages between the threads, and updates its state
//! to track the evolving state of the browsing context tree.
//!
//! The constellation acts as a logger, tracking any `warn!` messages from threads,
//! and converting any `error!` or `panic!` into a crash report.
//!
//! Since there is only one constellation, and its responsibilities include crash reporting,
//! it is very important that it does not panic.
//!
//! It's also important that the constellation not deadlock. In particular, we need
//! to be careful that we don't introduce any cycles in the can-block-on relation.
//! Blocking is typically introduced by `receiver.recv()`, which blocks waiting for the
//! sender to send some data. Servo tries to achieve deadlock-freedom by using the following
//! can-block-on relation:
//!
//! * Constellation can block on `Paint`
//! * Constellation can block on embedder
//! * Script can block on anything (other than script)
//! * Blocking is transitive (if T1 can block on T2 and T2 can block on T3 then T1 can block on T3)
//! * Nothing can block on itself!
//!
//! There is a complexity intoduced by IPC channels, since they do not support
//! non-blocking send. This means that as well as `receiver.recv()` blocking,
//! `sender.send(data)` can also block when the IPC buffer is full. For this reason it is
//! very important that all IPC receivers where we depend on non-blocking send
//! use a router to route IPC messages to an mpsc channel. The reason why that solves
//! the problem is that under the hood, the router uses a dedicated thread to forward
//! messages, and:
//!
//! * Anything (other than a routing thread) can block on a routing thread
//!
//! See <https://github.com/servo/servo/issues/14704>

use std::borrow::ToOwned;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::marker::PhantomData;
use std::mem::replace;
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{process, thread};

use accesskit::{ActionRequest, TreeId};
use background_hang_monitor_api::{
    BackgroundHangMonitorControlMsg, BackgroundHangMonitorRegister, HangAlert,
};
use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use crossbeam_channel::{Receiver, Select, Sender, unbounded};
#[cfg(feature = "devtools")]
use devtools_traits::{
    ChromeToDevtoolsControlMsg, DevtoolsControlMsg, DevtoolsPageInfo, NavigationState,
    ScriptToDevtoolsControlMsg,
};
#[cfg(feature = "multiprocess")]
use embedder_traits::resources::ResourceBytes;
use embedder_traits::resources::{self, Resource};
use embedder_traits::user_contents::{UserContentManagerId, UserContents};
use embedder_traits::{
    KEEPS_SPARE_PROCESS,
    AnimationState, ContextMenuAction, EmbedderControlId, EmbedderControlResponse, EmbedderMsg, EmbedderProxy,
    FocusSequenceNumber, GenericEmbedderProxy, InputEvent, InputEventAndId, InputEventOutcome,
    JSValue, JavaScriptEvaluationError, JavaScriptEvaluationId, KeyboardEvent, LoadStatus,
    MediaSessionActionType,
    MediaSessionEvent, MediaSessionPlaybackState, MouseButtonAction, MouseButtonEvent,
    NewWebViewDetails, PaintHitTestResult, Theme, TouchEventType, ViewportDetails, WakeLockDelegate, WakeLockType,
    WebDriverCommandMsg, WebDriverLoadStatus, WebDriverLoadStatusMessage, WebDriverScriptCommand,
    debugging,
};
use euclid::default::Size2D as UntypedSize2D;
use fonts::SystemFontServiceProxy;
use http::{HeaderMap, Method};
use http::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LOCATION, CONTENT_TYPE,
};
use ipc_channel::router::ROUTER;
use keyboard_types::{Key, KeyState, Modifiers, NamedKey};
use layout_api::{LayoutFactory, ScriptThreadFactory};
use log::{debug, error, info, trace, warn};
use media::WindowGLContext;
use net::image_cache::ImageCacheFactoryImpl;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::opener_policy;
use net_traits::page_policies::{self, AppLinks};
use net_traits::page_redirects::{self, PageRedirect};
use net_traits::pub_domains::Site;
use net_traits::request::{Referrer, UpgradeInsecureNavigations};
use net_traits::cookie_context::FramePlace;
use net_traits::service_workers::{
    Partition,
    self, ScriptFailure, ScriptQuestion, StorageKey, ToWorkers, let_go_all_of,
};
use net_traits::{self, AsyncRuntime, CoreResourceMsg, ReferrerPolicy, FetchThread, ResourceThreads};
use paint_api::{
    CrossProcessPaintApi, PaintMessage, PaintProxy, PinchZoomInfos, PipelineExitSource, SendableFrameTree,
    WebRenderExternalImageIdManager,
};
use profile_traits::mem::ProfilerMsg;
use profile_traits::{mem, time};
use rand::rngs::SmallRng;
use rand::seq::IndexedRandom;
use rand::{RngExt, SeedableRng, make_rng};
use rustc_hash::{FxHashMap, FxHashSet};
use script_traits::{
    ConstellationInputEvent, DiscardBrowsingContext, DocumentActivity, MouseButtons,
    NewPipelineInfo, ScriptThreadMessage, UpdatePipelineIdReason, WebViewState,
};
use servo_background_hang_monitor::HangMonitorRegister;
use servo_base::generic_channel;
use servo_base::generic_channel::{
    GenericCallback, GenericSend, GenericSender, RoutedReceiver, SendError,
};
use servo_base::Epoch;
use servo_base::id::{
    BrowsingContextId, CONSTELLATION_PIPELINE_NAMESPACE_ID, FIRST_CONTENT_PIPELINE_NAMESPACE_ID,
    BroadcastChannelRouterId, HistoryStateId, MessagePortId, MessagePortRouterId, PainterId,
    PipelineId, PipelineNamespace,
    PipelineNamespaceId, PipelineNamespaceRequest, ScriptEventLoopId, TEST_WEBVIEW_ID, WebViewId,
    WorkerId,
};
use servo_base::threadboost::{BoostAffinity, ThreadPriority};
#[cfg(feature = "bluetooth")]
use servo_bluetooth_traits::BluetoothRequest;
use servo_canvas::canvas_paint_thread::{CanvasOwner, CanvasPaintThread, ConstellationCanvasMsg};
use servo_canvas_traits::canvas::{CanvasId, CanvasMsg};
use servo_config::{opts, pref};
use servo_constellation_traits::navigation_entries::{
    NavigationEntry, NavigationEntryId, NavigationKind, NavigationState,
};
use servo_constellation_traits::service_workers::ServiceWorkerFrameType;
use servo_constellation_traits::{
    AuxiliaryWebViewCreationRequest, AuxiliaryWebViewCreationResponse, ConstellationInterest,
    EmbedderToConstellationMessage, HistoryTraversalSource, IFrameLoadInfo, IFrameLoadInfoWithData,
    IFrameSizeMsg, LeavingWindow, LoadData, LoadOrigin, LogEntry, MessagePortMsg, NavigationHistoryBehavior,
    NavigationRequestId,
    PageRole, PaintMetricEvent, PortMessageTask, PortTransferInfo, ProcessOwner, ProcessUse,
    RemoteFocusOperation,
    ScreenshotReadinessResponse, ScriptToConstellationMessage, ScrollStateUpdate,
    SessionHistoryTraversalRequest, StructuredSerializedData, TargetSnapshotParams,
    TraversalDirection, UserContentManagerAction, WindowSizeType, WorkerAnimationFrameTick,
};
use servo_url::origin::{BROWSER_SCHEME, EXTENSION_SCHEME};
use servo_url::outside::{OutsideLink, leads_outside};
use servo_url::{Host, ImmutableOrigin, MutableOrigin, ServoUrl};
use storage_traits::StorageThreads;
use storage_traits::cache_storage::CacheStorageThreadMessage;
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::{PreparedStorage, WebStorageThreadMsg, WebStorageType};
#[cfg(feature = "webgpu")]
use webgpu_traits::{WebGPU, WebGPURequest};

use super::embedder::ConstellationToEmbedderMsg;
use crate::broadcastchannel::BroadcastChannels;
use crate::browsingcontext::{
    AllBrowsingContextsIterator, BrowsingContext, FullyActiveBrowsingContextsIterator,
    NewBrowsingContextInfo,
};
use crate::constellation_webview::{ConstellationWebView, OngoingHistoryTraversalRequest};
use crate::event_loop::EventLoop;
use crate::gateway::{self, FromScript};
use crate::pipeline::Pipeline;
use crate::port_holders::PortHolders;
use crate::service_workers::{Page, ServiceWorkers, World};
use crate::session_history::{
    JointSessionHistory, NeedsToReload, Place, SessionHistoryChange, SessionHistoryDiff,
};
use crate::web_locks::WebLocks;

struct PendingApprovalNavigation {
    /// Sanderling: the request that the embedder answers.
    request_id: NavigationRequestId,
    load_data: LoadData,
    history_behaviour: NavigationHistoryBehavior,
    target_snapshot_params: TargetSnapshotParams,
}

/// Changed for Sanderling: a page can ask for another address before the embedder has answered. The
/// newest one is the last.
type PendingApprovalNavigations = FxHashMap<PipelineId, Vec<PendingApprovalNavigation>>;

/// Added for Sanderling: for how many addresses of one page answers are awaited. A page that asks
/// for more loses the oldest.
const MOST_PENDING_APPROVALS: usize = 8;

#[derive(Debug)]
/// The state used by MessagePortInfo to represent the various states the port can be in.
enum TransferState {
    /// The port is currently managed by a given global,
    /// identified by its router id.
    Managed(MessagePortRouterId),
    /// The port is currently in-transfer,
    /// and incoming tasks should be buffered until it becomes managed again.
    TransferInProgress(VecDeque<PortMessageTask>),
    /// A global has requested the transfer to be completed,
    /// it's pending a confirmation of either failure or success to complete the transfer.
    CompletionInProgress(MessagePortRouterId),
    /// While a completion of a transfer was in progress, the port was shipped,
    /// hence the transfer failed to complete.
    /// We start buffering incoming messages,
    /// while awaiting the return of the previous buffer from the global
    /// that failed to complete the transfer.
    CompletionFailed(VecDeque<PortMessageTask>),
    /// While a completion failed, another global requested to complete the transfer.
    /// We are still buffering messages, and awaiting the return of the buffer from the global who failed.
    CompletionRequested(MessagePortRouterId, VecDeque<PortMessageTask>),
}

#[derive(Debug)]
/// Info related to a message-port tracked by the constellation.
struct MessagePortInfo {
    /// The current state of the messageport.
    state: TransferState,

    /// The id of the entangled port, if any.
    entangled_with: Option<MessagePortId>,
}

/// Added for Sanderling. Each page keeps its group.
pub(crate) type BrowsingContextGroupRef = Rc<RefCell<BrowsingContextGroup>>;

/// Added for Sanderling: for a page whose address has led elsewhere, where no body is sent.
fn remove_body_headers(headers: &mut HeaderMap) {
    for name in [
        CONTENT_ENCODING,
        CONTENT_LANGUAGE,
        CONTENT_LOCATION,
        CONTENT_TYPE,
    ] {
        headers.remove(name);
    }
}

/// A browsing context group.
///
/// <https://html.spec.whatwg.org/multipage/#browsing-context-group>
#[derive(Default)]
pub(crate) struct BrowsingContextGroup {
    /// The set of all event loops in this BrowsingContextGroup.
    /// We store the event loops in a map
    /// indexed by registered domain name (as a `Host`) to event loops.
    /// It is important that scripts with the same eTLD+1,
    /// who are part of the same browsing-context group
    /// share an event loop, since they can use `document.domain`
    /// to become same-origin, at which point they can share DOM objects.
    event_loops: HashMap<Host, Weak<EventLoop>>,

    /// Sanderling: for the page of a tab that is debugged. All of the group's processes can stand
    /// still then, and no process is in two groups.
    debugger: Option<debugging::Session>,
}

struct WorkerAnimationFrameProvider {
    webview_id: WebViewId,
    pipeline_id: PipelineId,
    sender: GenericSender<WorkerAnimationFrameTick>,
    tick_pending: bool,
}

/// Sanderling: the name under which a browsing context group keeps the event loop for this origin.
fn event_loop_host(origin: &ImmutableOrigin) -> Option<Host> {
    match Site::from_origin(origin) {
        // An extension never shares a process with a site that has the same name.
        Site::Tuple { scheme, host } if scheme == EXTENSION_SCHEME => {
            Some(Host::Domain(format!("{host}.extension/")))
        },
        // Nor do the browser's own pages.
        Site::Tuple { scheme, host } if scheme == BROWSER_SCHEME => {
            Some(Host::Domain(format!("{host}.browser/")))
        },
        Site::Tuple { host, .. } => Some(host),
        Site::Opaque(_) => None,
    }
}

/// The `Constellation` itself. In the servo browser, there is one
/// constellation, which maintains all of the browser global data.
/// In embedded applications, there may be more than one constellation,
/// which are independent of each other.
///
/// The constellation may be in a different process from the pipelines,
/// and communicates using IPC.
///
/// It is parameterized over a `LayoutThreadFactory` and a
/// `ScriptThreadFactory` (which in practice are implemented by
/// `LayoutThread` in the `layout` crate, and `ScriptThread` in
/// the `script` crate). Script and layout communicate using a `Message`
/// type.
pub struct Constellation<STF> {
    /// An ipc-sender/threaded-receiver pair
    /// to facilitate installing pipeline namespaces in threads
    /// via a per-process installer.
    namespace_receiver: RoutedReceiver<PipelineNamespaceRequest>,
    pub(crate) namespace_ipc_sender: GenericSender<PipelineNamespaceRequest>,

    /// A [`Vec`] of all [`EventLoop`]s that have been created for this [`Constellation`].
    /// This will be cleaned up periodically. This stores weak references so that [`EventLoop`]s
    /// can be stopped when they are no longer used.
    event_loops: Vec<Weak<EventLoop>>,

    /// Added for Sanderling: a process that waits for the next site, and whether it is for private
    /// windows. Without it, each new site would wait until a process has started. It has the rights
    /// of no site until it gets a page.
    spare_event_loop: Option<(bool, Rc<EventLoop>)>,

    /// An IPC channel for script threads to send messages to the constellation.
    /// This is the script threads' view of `script_receiver`.
    pub(crate) script_sender: GenericSender<(WebViewId, PipelineId, ScriptToConstellationMessage)>,

    /// A channel for the constellation to receive messages from script threads.
    /// This is the constellation's view of `script_sender`.
    script_receiver:
        Receiver<Result<(WebViewId, PipelineId, ScriptToConstellationMessage), SendError>>,

    /// Sanderling: the messages of the processes that run pages, see `gateway`.
    page_process_receiver: Receiver<Result<FromScript, SendError>>,
    pub(crate) page_process_sender: Sender<Result<FromScript, SendError>>,

    /// A handle to register components for hang monitoring.
    /// None when in multiprocess mode.
    pub(crate) background_monitor_register: Option<Box<dyn BackgroundHangMonitorRegister>>,

    /// In single process mode, a join handle on the BHM worker thread.
    background_monitor_register_join_handle: Option<JoinHandle<()>>,

    /// When running in single-process mode, this is a channel to the shared BackgroundHangMonitor
    /// for all [`EventLoop`]s. This will be `None` in multiprocess mode.
    background_monitor_control_sender: Option<GenericSender<BackgroundHangMonitorControlMsg>>,

    /// A channel for the background hang monitor to send messages
    /// to the constellation.
    #[cfg_attr(not(feature = "multiprocess"), expect(unused))]
    pub(crate) background_hang_monitor_sender: GenericSender<HangAlert>,

    /// A channel for the constellation to receiver messages
    /// from the background hang monitor.
    background_hang_monitor_receiver: RoutedReceiver<HangAlert>,

    /// Added for Sanderling: everything about service workers.
    service_workers: ServiceWorkers,

    /// Added for Sanderling: what the network code and others have to say to them.
    to_workers_receiver: Receiver<ToWorkers>,

    /// A factory for creating layouts. This allows customizing the kind
    /// of layout created for a [`Constellation`] and prevents a circular crate
    /// dependency between script and layout.
    pub(crate) layout_factory: Arc<dyn LayoutFactory>,

    /// A channel for the embedder (renderer and libservo) to send messages to the [`Constellation`].
    embedder_to_constellation_receiver: Receiver<EmbedderToConstellationMessage>,

    /// A channel through which messages can be sent to the embedder. This is not used by the `Constellation`
    /// itself but only needed to create an `EventLoop`.
    /// Messages from the `Constellation` to the embedder are sent using the `constellation_to_embedder_proxy`
    pub(crate) embedder_proxy: EmbedderProxy,

    /// A channel through which messages can be sent to the embedder.
    pub(crate) constellation_to_embedder_proxy: GenericEmbedderProxy<ConstellationToEmbedderMsg>,

    /// A channel (the implementation of which is port-specific) for the
    /// constellation to send messages to `Paint`.
    pub(crate) paint_proxy: PaintProxy,

    /// Bookkeeping data for all webviews in the constellation.
    webviews: FxHashMap<WebViewId, ConstellationWebView>,

    /// Channels for the constellation to send messages to the public
    /// resource-related threads. There are two groups of resource threads: one
    /// for public browsing, and one for private browsing.
    pub(crate) public_resource_threads: ResourceThreads,

    /// Channels for the constellation to send messages to the private
    /// resource-related threads.  There are two groups of resource
    /// threads: one for public browsing, and one for private
    /// browsing.
    pub(crate) private_resource_threads: ResourceThreads,

    /// Channels for the constellation to send messages to the public
    /// storage-related threads. There are two groups of storage threads: one
    /// for public browsing, and one for private browsing.
    pub(crate) public_storage_threads: StorageThreads,

    /// Channels for the constellation to send messages to the private
    /// storage-related threads.  There are two groups of storage
    /// threads: one for public browsing, and one for private
    /// browsing.
    pub(crate) private_storage_threads: StorageThreads,

    /// A channel for the constellation to send messages to the font
    /// cache thread.
    pub(crate) system_font_service: Arc<SystemFontServiceProxy>,

    /// A channel for the constellation to send messages to the
    /// devtools thread.
    #[cfg(feature = "devtools")]
    pub(crate) devtools_sender: Option<Sender<DevtoolsControlMsg>>,

    /// A (potentially) IPC-based channel to the developer tools, if enabled. This allows
    /// `EventLoop`s to send messages to then. Shared with all `EventLoop`s.
    #[cfg(feature = "devtools")]
    pub script_to_devtools_callback: OnceCell<Option<GenericCallback<ScriptToDevtoolsControlMsg>>>,

    /// An IPC channel for the constellation to send messages to the
    /// bluetooth thread.
    #[cfg(feature = "bluetooth")]
    pub(crate) bluetooth_ipc_sender: GenericSender<BluetoothRequest>,

    /// A channel for the constellation to send messages to the
    /// time profiler thread.
    pub(crate) time_profiler_chan: time::ProfilerChan,

    /// A channel for the constellation to send messages to the
    /// memory profiler thread.
    pub(crate) mem_profiler_chan: mem::ProfilerChan,

    /// Names of images that processes with WebGPU may use, and the proofs that a process was given one.
    pub(crate) webrender_external_image_id_manager: WebRenderExternalImageIdManager,

    /// Sanderling: where the painters find what canvases show.
    #[cfg(feature = "webgpu")]
    canvas_fronts: webgpu::apart::WebGLFronts,

    /// A map of message-port Id to info.
    message_ports: FxHashMap<MessagePortId, MessagePortInfo>,

    /// A map of router-id to ipc-sender, to route messages to ports.
    message_port_routers: FxHashMap<MessagePortRouterId, GenericCallback<MessagePortMsg>>,

    /// Sanderling: the process that registered each message-port router, or none if that is this one.
    /// Only that process may use it.
    message_port_router_owners: FxHashMap<MessagePortRouterId, Option<ScriptEventLoopId>>,

    /// Sanderling: which processes may use a message port.
    port_holders: PortHolders,

    /// Sanderling: the pipeline namespace that registered each broadcast-channel router.
    broadcast_channel_router_owners: FxHashMap<BroadcastChannelRouterId, PipelineNamespaceId>,

    /// Bookkeeping for BroadcastChannel functionnality.
    broadcast_channels: BroadcastChannels,

    /// Added for Sanderling: the locks that the pages of an origin share.
    web_locks: WebLocks,

    /// Tracks which pipelines have registered interest in each notification category.
    pipeline_interests: FxHashMap<ConstellationInterest, FxHashSet<PipelineId>>,

    /// The set of all the pipelines in the browser.  (See the `pipeline` module
    /// for more details.)
    pipelines: FxHashMap<PipelineId, Pipeline>,

    worker_animation_frame_providers: FxHashMap<WorkerId, WorkerAnimationFrameProvider>,

    /// The set of all the browsing contexts in the browser.
    browsing_contexts: FxHashMap<BrowsingContextId, BrowsingContext>,

    /// Pipeline IDs are namespaced in order to avoid name collisions,
    /// and the namespaces are allocated by the constellation.
    next_pipeline_namespace_id: Cell<PipelineNamespaceId>,

    /// Senders to notify WebDriver of navigation events, keyed by webview.
    webdriver_load_status_senders: FxHashMap<WebViewId, GenericSender<WebDriverLoadStatusMessage>>,

    /// The top-level browsing contexts with a navigation in progress, as last reported to
    /// WebDriver.
    webdriver_navigating_webviews: FxHashSet<WebViewId>,

    /// Are we shutting down?
    shutting_down: bool,

    /// Have we seen any warnings? Hopefully always empty!
    /// The buffer contains `(thread_name, reason)` entries.
    handled_warnings: VecDeque<(Option<String>, String)>,

    /// The random number generator and probability for closing pipelines.
    /// This is for testing the hardening of the constellation.
    random_pipeline_closure: Option<(SmallRng, f32)>,

    /// Phantom data that keeps the Rust type system happy.
    phantom: PhantomData<STF>,

    /// Entry point to create and get channels to a WebGLThread.
    #[cfg(feature = "webgl")]
    pub(crate) webgl_threads: Option<servo_canvas_traits::webgl::WebGLThreads>,

    /// The XR device registry
    pub(crate) webxr_registry: Option<webxr_api::Registry>,

    /// Lazily initialized channels for canvas paint thread.
    canvas: OnceCell<Sender<ConstellationCanvasMsg>>,

    /// Sanderling: for the canvases of each page process, the way to the painter on which only its own
    /// pictures pass.
    pub(crate) painters_of_processes: FxHashMap<ScriptEventLoopId, CrossProcessPaintApi>,

    /// Navigation requests from script awaiting approval from the embedder.
    pending_approval_navigations: PendingApprovalNavigations,

    /// Sanderling: where pages are sent by those of other processes, until they have let go.
    loads_by_others: FxHashMap<PipelineId, LoadData>,

    /// Added for Sanderling: the number of the last such request.
    last_navigation_request_id: NavigationRequestId,

    /// Sanderling: the addresses that led these frames to another site, until the page there loads.
    redirected_urls: FxHashMap<BrowsingContextId, (PipelineId, Vec<UrlWithBlobClaim>)>,

    /// Sanderling: the groups of pages that are about to be loaded, if they are to have new ones.
    /// See [`Self::handle_opener_policy`].
    new_groups: FxHashMap<PipelineId, BrowsingContextGroupRef>,

    /// Sanderling: where the network code asks about answers for pages that need a new group.
    opener_policy_receiver: Receiver<opener_policy::Question>,

    /// Bitmask which indicates which combination of mouse buttons are
    /// currently being pressed.
    pressed_mouse_buttons: MouseButtons,

    /// The currently activated keyboard modifiers.
    active_keyboard_modifiers: Modifiers,

    /// If True, exits on thread failure instead of displaying about:failure
    hard_fail: bool,

    /// Pipeline ID of the active media session.
    active_media_session: Option<PipelineId>,

    /// Added for Sanderling: see [`Self::keep_screen_on`].
    pages_that_keep_screen_on: FxHashSet<PipelineId>,

    /// Provider for OS-level screen wake lock acquisition and release.
    wake_lock_provider: Box<dyn WakeLockDelegate>,

    /// The image bytes associated with the BrokenImageIcon embedder resource.
    /// Read during startup and provided to image caches that are created
    /// on an as-needed basis, rather than retrieving it every time.
    #[cfg(feature = "multiprocess")]
    pub(crate) broken_image_icon_data: ResourceBytes,

    /// The process manager.
    #[cfg(feature = "multiprocess")]
    pub(crate) process_manager: crate::process_manager::ProcessManager,

    /// The async runtime.
    async_runtime: Box<dyn AsyncRuntime>,

    /// A vector of [`JoinHandle`]s used to ensure full termination of threaded [`EventLoop`]s
    /// which are runnning in the same process.
    event_loop_join_handles: Vec<JoinHandle<()>>,

    /// A list of URLs that can access privileged internal APIs.
    pub(crate) privileged_urls: Vec<ServoUrl>,

    /// The [`ImageCacheFactory`] to use for all `ScriptThread`s when we are running in
    /// single-process mode. In multi-process mode, each process will create its own
    /// [`ImageCacheFactoryImpl`].
    pub(crate) image_cache_factory: Arc<ImageCacheFactoryImpl>,

    /// A map from `UserContentManagerId` to the `UserContents` for that manager.
    /// Multiple `WebView`s can share the same `UserContentManager` and any mutations
    /// to the `UserContents` need to be forwared to all the `ScriptThread`s that host
    /// the relevant `WebView`.
    pub(crate) user_contents_for_manager_id: FxHashMap<UserContentManagerId, UserContents>,

    /// Whether Servo is online or not. This is controlled by the embedder.
    online: bool,

    /// Added for Sanderling: how long pages that were left are kept for going back. `None` is for
    /// as long as `session_history_max_length` allows.
    keep_left_pages_for: Option<Duration>,

    /// Added for Sanderling: when to look for pages that were left that long ago.
    look_for_left_pages_at: Option<Instant>,

    /// Sanderling: when to look for processes that nothing needs any more.
    look_for_unneeded_processes_at: Option<Instant>,

    /// Added for Sanderling: scripts of the embedder for tabs whose first page is still on its way.
    early_scripts: Vec<EarlyScript>,

    /// Added for Sanderling: the processes that the browser waits for, as they run a script of its
    /// own. No other one may answer.
    scripts_of_browser: FxHashMap<JavaScriptEvaluationId, ScriptEventLoopId>,
}

/// Added for Sanderling: see `Constellation::run_early_scripts`.
struct EarlyScript {
    webview_id: WebViewId,
    evaluation_id: JavaScriptEvaluationId,
    script: String,
    give_up_at: Instant,
}

/// Added for Sanderling: how long a script waits for the first page of its tab.
const EARLY_SCRIPT_WAITS_FOR: Duration = Duration::from_secs(5);

/// State needed to construct a constellation.
pub struct InitialConstellationState {
    /// A channel through which messages can be sent to the embedder. This is not used by the `Constellation`
    /// itself but only needed to create an `EventLoop`.
    /// Messages from the `Constellation` to the embedder are sent using the `constellation_to_embedder_proxy`
    pub embedder_proxy: EmbedderProxy,

    /// A channel through which messages can be sent to the embedder.
    pub constellation_to_embedder_proxy: GenericEmbedderProxy<ConstellationToEmbedderMsg>,

    /// A channel through which messages can be sent to `Paint` in-process.
    pub paint_proxy: PaintProxy,

    /// A channel to the developer tools, if applicable.
    #[cfg(feature = "devtools")]
    pub devtools_sender: Option<Sender<DevtoolsControlMsg>>,

    /// A channel to the bluetooth thread.
    #[cfg(feature = "bluetooth")]
    pub bluetooth_thread: GenericSender<BluetoothRequest>,

    /// A proxy to the `SystemFontService` which manages the list of system fonts.
    pub system_font_service: Arc<SystemFontServiceProxy>,

    /// A channel to the resource thread.
    pub public_resource_threads: ResourceThreads,

    /// A channel to the resource thread.
    pub private_resource_threads: ResourceThreads,

    /// A channel to the storage thread.
    pub public_storage_threads: StorageThreads,

    /// A channel to the storage thread.
    pub private_storage_threads: StorageThreads,

    /// A channel to the time profiler thread.
    pub time_profiler_chan: time::ProfilerChan,

    /// A channel to the memory profiler thread.
    pub mem_profiler_chan: mem::ProfilerChan,

    /// A [`WebRenderExternalImageIdManager`] used to lazily start up the WebGPU threads.
    pub webrender_external_image_id_manager: WebRenderExternalImageIdManager,

    /// Sanderling: where the painters find what canvases show.
    #[cfg(feature = "webgpu")]
    pub canvas_fronts: webgpu::apart::WebGLFronts,

    /// Entry point to create and get channels to a WebGLThread.
    #[cfg(feature = "webgl")]
    pub webgl_threads: Option<servo_canvas_traits::webgl::WebGLThreads>,

    /// The XR device registry
    pub webxr_registry: Option<webxr_api::Registry>,

    /// A list of URLs that can access privileged internal APIs.
    pub privileged_urls: Vec<ServoUrl>,

    /// The async runtime.
    pub async_runtime: Box<dyn AsyncRuntime>,

    /// The wake lock provider for acquiring and releasing OS-level screen wake locks.
    pub wake_lock_provider: Box<dyn WakeLockDelegate>,
}

/// The number of warnings to include in each crash report.
const WARNINGS_BUFFER_SIZE: usize = 32;

/// Changed for Sanderling: how many history entries of any kind keep their documents.
const MAX_ALIVE_ENTRIES: usize = 20;

/// Changed for Sanderling: an empty page that stands for one that sleeps. The embedder goes back
/// in history to wake it. `sanderling` has the same address in tabs.rs.
const SLEEPING_PAGE: &str = "about:blank#sanderling-asleep";

impl<STF> Constellation<STF>
where
    STF: ScriptThreadFactory,
{
    /// Create a new constellation thread.
    #[servo_tracing::instrument(skip(state, layout_factory))]
    pub fn start(
        embedder_to_constellation_receiver: Receiver<EmbedderToConstellationMessage>,
        state: InitialConstellationState,
        layout_factory: Arc<dyn LayoutFactory>,
        random_pipeline_closure_probability: Option<f32>,
        random_pipeline_closure_seed: Option<usize>,
        hard_fail: bool,
    ) {
        thread::Builder::new()
            .name("Constellation".to_owned())
            .spawn(move || {
                servo_base::threadboost::boost_thread(ThreadPriority::Elevated, BoostAffinity::Boost);
                let (script_ipc_sender, script_ipc_receiver) =
                    generic_channel::channel().expect("ipc channel failure");
                let script_receiver = script_ipc_receiver.route_preserving_errors();

                let (page_process_sender, page_process_receiver) = unbounded();
                let (opener_policy_sender, opener_policy_receiver) = unbounded();
                opener_policy::answer_with(opener_policy_sender);

                let (namespace_ipc_sender, namespace_ipc_receiver) =
                    generic_channel::channel().expect("ipc channel failure");
                let namespace_receiver = namespace_ipc_receiver.route_preserving_errors();

                let (background_hang_monitor_ipc_sender, background_hang_monitor_ipc_receiver) =
                    generic_channel::channel().expect("ipc channel failure");
                let background_hang_monitor_receiver =
                    background_hang_monitor_ipc_receiver.route_preserving_errors();

                let (to_workers_sender, to_workers_receiver) = unbounded();
                service_workers::answer_with(to_workers_sender);
                let opts = opts::get();
                let is_kept = !opts.temporary_storage && pref!(dom_serviceworker_enabled);
                let folder = opts.config_dir.clone().filter(|_| is_kept);

                // If we are in multiprocess mode,
                // a dedicated per-process hang monitor will be initialized later inside the content process.
                // See run_content_process in servo/lib.rs

                let (
                    background_monitor_register,
                    background_monitor_register_join_handle,
                    background_monitor_control_sender
                ) = if opts::get().multiprocess {
                    (None, None, None)
                } else {
                    let (
                        background_hang_monitor_control_ipc_sender,
                        background_hang_monitor_control_ipc_receiver,
                    ) = generic_channel::channel().expect("ipc channel failure");
                    let (register, join_handle) = HangMonitorRegister::init(
                        background_hang_monitor_ipc_sender.clone(),
                        background_hang_monitor_control_ipc_receiver,
                        opts::get().background_hang_monitor,
                    );
                    (
                        Some(register),
                        Some(join_handle),
                        Some(background_hang_monitor_control_ipc_sender),
                    )
                };

                PipelineNamespace::install(CONSTELLATION_PIPELINE_NAMESPACE_ID);

                let broken_image_icon_data = resources::read_bytes(Resource::BrokenImageIcon);

                let mut constellation: Constellation<STF> = Constellation {
                    event_loops: Default::default(),
                    spare_event_loop: None,
                    service_workers: ServiceWorkers::new(folder),
                    to_workers_receiver,
                    namespace_receiver,
                    namespace_ipc_sender,
                    script_sender: script_ipc_sender,
                    background_hang_monitor_sender: background_hang_monitor_ipc_sender,
                    background_hang_monitor_receiver,
                    background_monitor_register,
                    background_monitor_register_join_handle,
                    background_monitor_control_sender,
                    script_receiver,
                    page_process_receiver,
                    page_process_sender,
                    embedder_to_constellation_receiver,
                    layout_factory,
                    embedder_proxy: state.embedder_proxy,
                    constellation_to_embedder_proxy: state.constellation_to_embedder_proxy,
                    paint_proxy: state.paint_proxy,
                    webviews: Default::default(),
                    #[cfg(feature = "devtools")]
                    devtools_sender: state.devtools_sender,
                    #[cfg(feature = "devtools")]
                    script_to_devtools_callback: Default::default(),
                    #[cfg(feature = "bluetooth")]
                    bluetooth_ipc_sender: state.bluetooth_thread,
                    public_resource_threads: state.public_resource_threads,
                    private_resource_threads: state.private_resource_threads,
                    public_storage_threads: state.public_storage_threads,
                    private_storage_threads: state.private_storage_threads,
                    system_font_service: state.system_font_service,
                    message_ports: Default::default(),
                    message_port_routers: Default::default(),
                    message_port_router_owners: Default::default(),
                    port_holders: Default::default(),
                    broadcast_channel_router_owners: Default::default(),
                    web_locks: Default::default(),
                    broadcast_channels: Default::default(),
                    pipeline_interests: Default::default(),
                    pipelines: Default::default(),
                    worker_animation_frame_providers: Default::default(),
                    browsing_contexts: Default::default(),
                    next_pipeline_namespace_id: Cell::new(FIRST_CONTENT_PIPELINE_NAMESPACE_ID),
                    time_profiler_chan: state.time_profiler_chan,
                    mem_profiler_chan: state.mem_profiler_chan.clone(),
                    phantom: PhantomData,
                    webdriver_load_status_senders: Default::default(),
                    webdriver_navigating_webviews: Default::default(),
                    webrender_external_image_id_manager: state.webrender_external_image_id_manager,
                    #[cfg(feature = "webgpu")]
                    canvas_fronts: state.canvas_fronts,
                    shutting_down: false,
                    handled_warnings: VecDeque::new(),
                    random_pipeline_closure: random_pipeline_closure_probability.map(|probability| {
                        let rng = random_pipeline_closure_seed
                            .map(|seed| SmallRng::seed_from_u64(seed as u64))
                            .unwrap_or_else(make_rng);
                        warn!("Randomly closing pipelines using seed {random_pipeline_closure_seed:?}.");
                        (rng, probability)
                    }),
                    #[cfg(feature = "webgl")]
                    webgl_threads: state.webgl_threads,
                    webxr_registry: state.webxr_registry,
                    canvas: OnceCell::new(),
                    painters_of_processes: Default::default(),
                    pending_approval_navigations: Default::default(),
                    loads_by_others: Default::default(),
                    last_navigation_request_id: Default::default(),
                    redirected_urls: Default::default(),
                    new_groups: Default::default(),
                    opener_policy_receiver,
                    pressed_mouse_buttons: MouseButtons::empty(),
                    active_keyboard_modifiers: Modifiers::empty(),
                    hard_fail,
                    active_media_session: None,
                    pages_that_keep_screen_on: Default::default(),
                    wake_lock_provider: state.wake_lock_provider,
                    #[cfg(feature = "multiprocess")]
                    broken_image_icon_data: broken_image_icon_data.clone(),
                    #[cfg(feature = "multiprocess")]
                    process_manager: crate::process_manager::ProcessManager::new(state.mem_profiler_chan),
                    async_runtime: state.async_runtime,
                    event_loop_join_handles: Default::default(),
                    privileged_urls: state.privileged_urls,
                    image_cache_factory: Arc::new(ImageCacheFactoryImpl::new(
                        broken_image_icon_data,
                    )),
                    user_contents_for_manager_id: Default::default(),
                    // Servo is online by default.
                    online: true,
                    keep_left_pages_for: None,
                    look_for_left_pages_at: None,
                    look_for_unneeded_processes_at: None,
                    early_scripts: Vec::new(),
                    scripts_of_browser: Default::default(),
                };

                constellation.run();
            })
            .expect("Thread spawning failed");
    }

    /// Whether or not the embedder has put Servo in online mode or offline mode.
    pub(crate) fn online(&self) -> bool {
        self.online
    }

    fn event_loops(&self) -> Vec<Rc<EventLoop>> {
        self.event_loops
            .iter()
            .filter_map(|weak_event_loop| weak_event_loop.upgrade())
            .collect()
    }

    pub(crate) fn add_event_loop(&mut self, event_loop: &Rc<EventLoop>) {
        self.event_loops.push(Rc::downgrade(event_loop));
    }

    pub(crate) fn add_event_loop_join_handle(&mut self, join_handle: JoinHandle<()>) {
        self.event_loop_join_handles.push(join_handle);
    }

    fn clean_up_finished_script_event_loops(&mut self) {
        self.event_loop_join_handles
            .retain(|join_handle| !join_handle.is_finished());
        self.event_loops
            .retain(|event_loop| event_loop.upgrade().is_some());
    }

    /// The main event loop for the constellation.
    fn run(&mut self) {
        self.prepare_spare_event_loop(false);
        while !self.shutting_down || !self.pipelines.is_empty() {
            // Randomly close a pipeline if --random-pipeline-closure-probability is set
            // This is for testing the hardening of the constellation.
            self.maybe_close_random_pipeline();
            self.handle_request();
            self.run_early_scripts();
            self.finish_completed_session_history_traversal_requests();
            self.clean_up_finished_script_event_loops();
            self.notify_leaving();
        }
        self.handle_shutdown();

        if !opts::get().multiprocess {
            style::global_style_data::StyleThreadPool::shutdown();
        }

        // Shut down the `FetchThread` if it has been started at any time.
        FetchThread::exit();

        // Note: the last thing the constellation does, is asking the embedder to
        // shut down. This helps ensure we've shut down all our internal threads before
        // de-initializing Servo (see the `thread_count` warning on MacOS).
        debug!("Asking embedding layer to complete shutdown.");
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::ShutdownComplete);
    }

    /// Helper that sends a message to the event loop of a given pipeline, logging the
    /// given failure message and returning `false` on failure.
    fn send_message_to_pipeline(
        &mut self,
        pipeline_id: PipelineId,
        message: ScriptThreadMessage,
        failure_message: &str,
    ) -> bool {
        let result = match self.pipelines.get(&pipeline_id) {
            Some(pipeline) => pipeline.event_loop.send(message),
            None => {
                warn!("{pipeline_id}: {failure_message}");
                return false;
            },
        };
        if let Err(err) = result {
            self.handle_send_error(pipeline_id, err);
        }
        true
    }

    /// Generate a new pipeline id namespace.
    pub(crate) fn next_pipeline_namespace_id(&self) -> PipelineNamespaceId {
        let pipeline_namespace_id = self.next_pipeline_namespace_id.get();
        self.next_pipeline_namespace_id
            .set(PipelineNamespaceId(pipeline_namespace_id.0 + 1));
        pipeline_namespace_id
    }

    /// Changed for Sanderling: the group in which a new page is loaded. The pages of one webview can
    /// be in different ones, see [`Self::handle_opener_policy`].
    fn group_for_new_pipeline(
        &self,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        parent_pipeline_id: Option<PipelineId>,
    ) -> Option<BrowsingContextGroupRef> {
        let page_there = || Some(self.browsing_contexts.get(&browsing_context_id)?.pipeline_id);
        parent_pipeline_id
            .or_else(page_there)
            .and_then(|page| self.pipelines.get(&page))
            .map(|pipeline| pipeline.group.clone())
            .or_else(|| Some(self.webviews.get(&webview_id)?.browsing_context_group()))
    }

    /// Sanderling: each page of a debugged tab gets a group of its own, and with it processes that
    /// have a debugger. So does the first page after that, whose processes have none again. None if
    /// the group can stay.
    fn group_for_debugger(
        group: &BrowsingContextGroupRef,
        webview_id: WebViewId,
    ) -> Option<BrowsingContextGroupRef> {
        let session = debugging::new_session(webview_id);
        let before = group.borrow().debugger;
        // The windows that a debugged page has opened go on together with it.
        if session.is_none() && !before.is_some_and(|before| before.is_of(webview_id)) {
            return None;
        }
        let group = BrowsingContextGroupRef::default();
        group.borrow_mut().debugger = session;
        Some(group)
    }

    /// Sanderling: call this when the page in a browsing context has changed.
    fn note_shown_to_debugger(&self, browsing_context_id: BrowsingContextId, page: PipelineId) {
        if let Some(pipeline) = self.pipelines.get(&page) &&
            pipeline.webview_id == browsing_context_id
        {
            debugging::note_shown(pipeline.webview_id, pipeline.group.borrow().debugger);
        }
    }

    /// Sanderling: whether scripts of a page may know of what is in this browsing context.
    fn is_in_group_of(&self, page: PipelineId, browsing_context_id: BrowsingContextId) -> bool {
        let other = (self.browsing_contexts.get(&browsing_context_id))
            .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id));
        match (self.pipelines.get(&page), other) {
            (Some(page), Some(other)) => Rc::ptr_eq(&page.group, &other.group),
            _ => false,
        }
    }

    /// Sanderling: whether a page may send a window of another process to this address. As in
    /// Chromium, it may do so with what is inside of it or of a page of the same origin, and with
    /// the windows that it opened or was opened by. The page around a frame can only be sent to
    /// another site once somebody has used the frame, so that advertisements do not take visitors
    /// away.
    ///
    /// The process has seen to the `sandbox` attribute of the frame.
    fn may_navigate(
        &self,
        page: PipelineId,
        window: BrowsingContextId,
        url: &ServoUrl,
        was_used: bool,
    ) -> bool {
        // This would be run in the page that is there.
        if url.scheme() == "javascript" || !self.is_in_group_of(page, window) {
            return false;
        }
        let page_in = |window: BrowsingContextId| {
            self.pipelines
                .get(&self.browsing_contexts.get(&window)?.pipeline_id)
        };
        let (Some(page), Some(there)) = (self.pipelines.get(&page), page_in(window)) else {
            return false;
        };
        let origin = page.load_data.page_origin();
        // Whether this is the page, one of its origin, or something inside of such a page.
        let is_within = |window: BrowsingContextId| {
            let mut next = page_in(window);
            while let Some(around) = next {
                if around.id == page.id || around.load_data.page_origin() == origin {
                    return true;
                }
                next = (self.browsing_contexts.get(&around.browsing_context_id))
                    .and_then(|context| self.pipelines.get(&context.parent_pipeline_id?));
            }
            false
        };
        if is_within(window) {
            return true;
        }
        if window != there.webview_id {
            return false;
        }
        // An address that is a page itself, which nobody could tell from one of the other site.
        if url.scheme() == "data" {
            return false;
        }
        if there.webview_id == page.webview_id {
            let is_same_site = || {
                let site = Site::from_origin(&url.origin());
                matches!(site, Site::Tuple { .. }) && site == Site::from_origin(&there.url.origin())
            };
            // Script counts a click for the pages around it and for those of the same origin.
            let has_seen_use = || {
                self.pipelines.values().any(|used| {
                    used.was_used &&
                        used.webview_id == page.webview_id &&
                        (used.id == page.id || used.load_data.page_origin() == origin)
                })
            };
            return is_same_site() || (was_used && has_seen_use());
        }
        page.opener == Some(window) || there.opener.is_some_and(is_within)
    }

    /// Sanderling: what the next page in a window takes over from the page there, as far as it can
    /// be believed. If the page around it is in the same process, that one may set it as it likes.
    /// Otherwise it can only ask for more restrictions than the browser knows of, never for less.
    fn check_leaving_window(&self, page: PipelineId, mut window: LeavingWindow) -> LeavingWindow {
        let Some(there) = self.pipelines.get(&page) else {
            return window;
        };
        let around = |page: &Pipeline| {
            (self.browsing_contexts.get(&page.browsing_context_id))
                .and_then(|context| self.pipelines.get(&context.parent_pipeline_id?))
        };
        let Some(parent) = around(there) else {
            window.creation_sandboxing_flag_set |= there.load_data.creation_sandboxing_flag_set;
            window.target_snapshot_params.sandboxing_flags |=
                there.target_snapshot_params.sandboxing_flags;
            window.inherited_secure_context = None;
            return window;
        };
        if parent.event_loop.id() == there.event_loop.id() {
            return window;
        }
        window.creation_sandboxing_flag_set |= there.load_data.creation_sandboxing_flag_set;
        window.target_snapshot_params.sandboxing_flags |=
            there.target_snapshot_params.sandboxing_flags;
        // This is an attribute of the frame, which only the page around it knows.
        window.target_snapshot_params.iframe_element_referrer_policy =
            there.target_snapshot_params.iframe_element_referrer_policy;
        let mut is_secure = window.inherited_secure_context == Some(true) &&
            there.load_data.inherited_secure_context != Some(false);
        let mut next = Some(parent);
        while let Some(page) = next {
            is_secure &= page.load_data.inherited_secure_context != Some(false) &&
                page.url.is_potentially_trustworthy();
            window.has_trustworthy_ancestor_origin |=
                page.load_data.page_origin().is_potentially_trustworthy();
            next = around(page);
        }
        window.inherited_secure_context = Some(is_secure);
        window
    }

    /// Sanderling: asks the page in a window to let go, for the page of another process that sends
    /// it to another address. The newest address wins.
    fn send_window_elsewhere(
        &mut self,
        window: BrowsingContextId,
        load_data: LoadData,
        history: NavigationHistoryBehavior,
    ) {
        let Some(context) = self.browsing_contexts.get(&window) else {
            return;
        };
        let pipeline_id = context.pipeline_id;
        let place_in_page = self.pipelines.get(&pipeline_id).and_then(|there| {
            let page_of = |url: &ServoUrl| {
                let mut url = url.clone();
                url.set_fragment(None);
                url
            };
            let is_same_page = load_data.url.fragment().is_some() &&
                page_of(&load_data.url) == page_of(&there.url);
            is_same_page.then(|| load_data.url.clone())
        });
        if place_in_page.is_none() {
            self.loads_by_others.insert(pipeline_id, load_data);
        }
        self.send_message_to_pipeline(
            pipeline_id,
            ScriptThreadMessage::LeaveForOther(pipeline_id, history, place_in_page),
            "Sent elsewhere after closure",
        );
    }

    fn set_event_loop(
        &mut self,
        event_loop: &Rc<EventLoop>,
        host: Host,
        group: &BrowsingContextGroupRef,
    ) {
        if group
            .borrow_mut()
            .event_loops
            .insert(host.clone(), Rc::downgrade(event_loop))
            .is_some_and(|old_event_loop| old_event_loop.strong_count() != 0)
        {
            warn!("Double-setting an event loop for {host:?}");
        }
    }

    fn get_event_loop_for_new_pipeline(
        &self,
        load_data: &LoadData,
        group: &BrowsingContextGroupRef,
        parent_pipeline_id: Option<PipelineId>,
        registered_domain_name: &Option<Host>,
    ) -> Option<Rc<EventLoop>> {
        // Never reuse an existing EventLoop when requesting a sandboxed origin.
        if load_data
            .creation_sandboxing_flag_set
            .contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG)
        {
            return None;
        }

        // If this is an about:blank or about:srcdoc load, it must share the creator's
        // event loop. This must match the logic in the ScriptThread when determining
        // the proper origin.
        if load_data.url.as_str() == "about:blank" || load_data.url.as_str() == "about:srcdoc" {
            if let Some(parent) =
                parent_pipeline_id.and_then(|pipeline_id| self.pipelines.get(&pipeline_id)) &&
                parent.event_loop.may_run(&load_data.load_origin)
            {
                return Some(parent.event_loop.clone());
            }

            if let Some(creator) = load_data
                .creator_pipeline_id
                .and_then(|pipeline_id| self.pipelines.get(&pipeline_id)) &&
                Rc::ptr_eq(&creator.group, group) &&
                creator.event_loop.may_run(&load_data.load_origin)
            {
                return Some(creator.event_loop.clone());
            }

            // This might happen if a new Pipeline is requested and in the meantime the parent
            // Pipeline has shut down. In this case, just make a new ScriptThread.
            // Sanderling: processes only get pages with an origin of their own site. This page
            // needs the one for its origin.
            if !opts::get().multiprocess {
                return None;
            }
        }

        let Some(registered_domain_name) = registered_domain_name else {
            return None;
        };

        (group.borrow().event_loops)
            .get(registered_domain_name)?
            .upgrade()
    }

    fn get_or_create_event_loop_for_new_pipeline(
        &mut self,
        group: &BrowsingContextGroupRef,
        parent_pipeline_id: Option<PipelineId>,
        load_data: &LoadData,
        is_private: bool,
    ) -> Result<Rc<EventLoop>, SendError> {
        let registered_domain_name = if load_data
            .creation_sandboxing_flag_set
            .contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG)
        {
            None
        } else {
            match (load_data.url.as_str(), &load_data.load_origin) {
                ("about:blank" | "about:srcdoc", LoadOrigin::Script(origin))
                    if opts::get().multiprocess =>
                {
                    event_loop_host(origin.immutable())
                },
                _ => event_loop_host(&load_data.url.origin()),
            }
        };

        if let Some(event_loop) = self.get_event_loop_for_new_pipeline(
            load_data,
            group,
            parent_pipeline_id,
            &registered_domain_name,
        ) {
            // Sanderling: whatever led here, two sites never share a process.
            if event_loop.has_room_for(load_data) {
                return Ok(event_loop);
            }
            error!("A page was about to get the process of another site");
        }

        let session = group.borrow().debugger;
        let waker = &self.embedder_proxy.event_loop_waker;
        let debugger = session.and_then(|session| debugging::connect(session, waker.clone_box()));
        // The spare one has no debugger.
        let spare = match &debugger {
            Some(_) => None,
            None => self.take_spare_event_loop(is_private, &load_data.url),
        };
        let event_loop = match spare {
            Some(event_loop) => event_loop,
            None => EventLoop::spawn(self, is_private, &load_data.url, debugger)?,
        };
        if let Some(registered_domain_name) = registered_domain_name {
            self.set_event_loop(&event_loop, registered_domain_name, group);
        }
        Ok(event_loop)
    }

    /// Added for Sanderling: starts a process for the next site, if none is waiting.
    fn prepare_spare_event_loop(&mut self, is_private: bool) {
        let has_one = (self.spare_event_loop.as_ref()).is_some_and(|(kind, _)| *kind == is_private);
        if has_one ||
            self.shutting_down ||
            !opts::get().multiprocess ||
            !KEEPS_SPARE_PROCESS.load(Ordering::Relaxed)
        {
            return;
        }
        match EventLoop::spawn(self, is_private, &ServoUrl::parse("about:blank").unwrap(), None) {
            Ok(event_loop) => self.spare_event_loop = Some((is_private, event_loop)),
            Err(error) => warn!("Could not start a process for the next site: {error}"),
        }
    }

    fn take_spare_event_loop(&mut self, is_private: bool, url: &ServoUrl) -> Option<Rc<EventLoop>> {
        let is_right = |(kind, event_loop): &mut (bool, Rc<EventLoop>)| {
            *kind == is_private && event_loop.is_right_kind_for(url)
        };
        self.spare_event_loop
            .take_if(is_right)
            .map(|(_, event_loop)| event_loop)
    }

    /// Added for Sanderling: a page cannot allow more in its frames than it has itself. That of a tab
    /// has nobody around it.
    fn limit_frame_features(&self, parent: Option<PipelineId>, load_data: &mut LoadData) {
        let Some(parent) = parent else {
            load_data.frame_features = None;
            return;
        };
        let features = load_data.frame_features.get_or_insert_default();
        let parent = self.pipelines.get(&parent);
        features.limit(|feature| parent.is_some_and(|parent| parent.may_use(feature)));
    }

    /// Helper function for creating a pipeline
    #[expect(clippy::too_many_arguments)]
    fn new_pipeline(
        &mut self,
        new_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        parent_pipeline_id: Option<PipelineId>,
        mut opener: Option<BrowsingContextId>,
        initial_viewport_details: ViewportDetails,
        // TODO: we have to provide ownership of the LoadData
        // here, because it will be send on an ipc channel,
        // and ipc channels take onership of their data.
        // https://github.com/servo/ipc-channel/issues/138
        mut load_data: LoadData,
        is_private: bool,
        target_snapshot_params: TargetSnapshotParams,
        name: Option<String>,
    ) {
        if self.shutting_down {
            return;
        }
        load_data.parent_place = parent_pipeline_id
            .and_then(|parent| self.pipelines.get(&parent))
            .map(Pipeline::frame_place);
        self.limit_frame_features(parent_pipeline_id, &mut load_data);
        load_data.privacy_control =
            page_policies::settle_privacy_control(new_pipeline_id, parent_pipeline_id);

        debug!("Creating new pipeline ({new_pipeline_id:?}) in {browsing_context_id}");
        let (webview_hidden, webview_state) = {
            let Some(webview) = self.webviews.get(&webview_id) else {
                warn!("Tried to create Pipeline for unknown WebViewId: {webview_id:?}");
                return;
            };
            (webview.hidden(), webview.state())
        };

        // Sanderling: a page without a server has the policy of the page that opened it.
        let creator = load_data.creator_pipeline_id.or(parent_pipeline_id);
        let has_server = matches!(load_data.url.scheme(), "http" | "https");
        page_policies::open(
            new_pipeline_id,
            parent_pipeline_id,
            creator.filter(|_| !has_server),
        );
        if parent_pipeline_id.is_some() {
            let flags = load_data.creation_sandboxing_flag_set |
                target_snapshot_params.sandboxing_flags;
            page_policies::limit_app_links(new_pipeline_id, AppLinks::for_frame(flags));
        }

        let flags = load_data.creation_sandboxing_flag_set | target_snapshot_params.sandboxing_flags;
        if flags.contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG) {
            service_workers::bar(new_pipeline_id);
        } else if !has_server && let Some(creator) = creator {
            self.inherit_service_worker(new_pipeline_id, &load_data, creator);
        }

        let page_there = (self.browsing_contexts.get(&browsing_context_id))
            .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id));
        if parent_pipeline_id.is_none() &&
            let Some(page) = page_there
        {
            page_policies::replaces(
                new_pipeline_id,
                page.id,
                page.load_data.is_initial_about_blank,
                !load_data.creation_sandboxing_flag_set.is_empty(),
            );
        }

        // Sanderling: see `follow_redirect`.
        if let Some((source_id, urls)) = self.redirected_urls.remove(&browsing_context_id) {
            page_redirects::note_earlier_urls(new_pipeline_id, urls);
            page_policies::goes_on(new_pipeline_id, source_id);
        }

        let group = match self.new_groups.remove(&new_pipeline_id) {
            Some(group) => Some(group),
            None => {
                let group = self.group_for_new_pipeline(
                    browsing_context_id,
                    webview_id,
                    parent_pipeline_id,
                );
                let other = (group.as_ref())
                    .filter(|_| parent_pipeline_id.is_none())
                    .and_then(|group| Self::group_for_debugger(group, webview_id));
                if other.is_some() {
                    opener = None;
                }
                other.or(group)
            },
        };
        let Some(group) = group else {
            return warn!("{webview_id:?}: Tried to create a pipeline after closure");
        };

        let event_loop = match self.get_or_create_event_loop_for_new_pipeline(
            &group,
            parent_pipeline_id,
            &load_data,
            is_private,
        ) {
            Ok(event_loop) => event_loop,
            Err(error) => {
                error!("Could not start an event loop for {new_pipeline_id:?}: {error}");
                // Sanderling: there is no pipeline that this could be told about. Without it, the
                // tab would load forever.
                let reason = format!("Could not start: {error}");
                self.constellation_to_embedder_proxy
                    .send(ConstellationToEmbedderMsg::Panic(webview_id, reason, None));
                return;
            },
        };

        if let Some(parent) = parent_pipeline_id.and_then(|parent| self.pipelines.get(&parent)) &&
            !Rc::ptr_eq(&parent.event_loop, &event_loop)
        {
            parent.event_loop.note_page_elsewhere(new_pipeline_id);
        }

        let user_content_manager_id = self
            .webviews
            .get(&webview_id)
            .and_then(|webview| webview.user_content_manager_id);

        let new_pipeline_info = NewPipelineInfo {
            webview_state,
            parent_info: parent_pipeline_id,
            new_pipeline_id,
            browsing_context_id,
            opener,
            load_data,
            viewport_details: initial_viewport_details,
            user_content_manager_id,
            target_snapshot_params,
            frame_name: name,
        };
        let pipeline = match Pipeline::spawn(new_pipeline_info, event_loop, group, self, webview_hidden) {
            Ok(pipeline) => pipeline,
            Err(error) => return self.handle_send_error(new_pipeline_id, error),
        };

        assert!(!self.pipelines.contains_key(&new_pipeline_id));
        self.pipelines.insert(new_pipeline_id, pipeline);
    }

    /// Added for Sanderling: a page such as `about:blank` has the worker of the page that made it.
    fn inherit_service_worker(&self, page: PipelineId, load_data: &LoadData, creator: PipelineId) {
        let from = self.pipelines.get(&creator).map(|creator| self.page_of(creator));
        let origin = load_data.page_origin();
        if from.and_then(|from| from.partition).is_some_and(|(key, _)| key.origin == origin) {
            self.service_workers.inherit(page, creator);
        }
    }

    /// Get an iterator for the fully active browsing contexts in a subtree.
    fn fully_active_descendant_browsing_contexts_iter(
        &self,
        browsing_context_id: BrowsingContextId,
    ) -> FullyActiveBrowsingContextsIterator<'_> {
        FullyActiveBrowsingContextsIterator::new(
            browsing_context_id,
            &self.browsing_contexts,
            &self.pipelines,
        )
    }

    /// Get an iterator for the fully active browsing contexts in a tree.
    fn fully_active_browsing_contexts_iter(
        &self,
        webview_id: WebViewId,
    ) -> FullyActiveBrowsingContextsIterator<'_> {
        self.fully_active_descendant_browsing_contexts_iter(BrowsingContextId::from(webview_id))
    }

    /// Get an iterator for the browsing contexts in a subtree.
    fn all_descendant_browsing_contexts_iter(
        &self,
        browsing_context_id: BrowsingContextId,
    ) -> AllBrowsingContextsIterator<'_> {
        AllBrowsingContextsIterator {
            stack: vec![browsing_context_id],
            pipelines: &self.pipelines,
            browsing_contexts: &self.browsing_contexts,
        }
    }

    /// Enumerate the specified browsing context's ancestor pipelines up to
    /// the top-level pipeline.
    fn ancestor_pipelines_of_browsing_context_iter(
        &self,
        browsing_context_id: BrowsingContextId,
    ) -> impl Iterator<Item = &Pipeline> + '_ {
        let mut state: Option<PipelineId> = self
            .browsing_contexts
            .get(&browsing_context_id)
            .and_then(|browsing_context| browsing_context.parent_pipeline_id);
        std::iter::from_fn(move || {
            if let Some(pipeline_id) = state {
                let pipeline = self.pipelines.get(&pipeline_id)?;
                let browsing_context = self.browsing_contexts.get(&pipeline.browsing_context_id)?;
                state = browsing_context.parent_pipeline_id;
                Some(pipeline)
            } else {
                None
            }
        })
    }

    /// Enumerate the specified browsing context's ancestor-or-self pipelines up
    /// to the top-level pipeline.
    fn ancestor_or_self_pipelines_of_browsing_context_iter(
        &self,
        browsing_context_id: BrowsingContextId,
    ) -> impl Iterator<Item = &Pipeline> + '_ {
        let this_pipeline = self
            .browsing_contexts
            .get(&browsing_context_id)
            .map(|browsing_context| browsing_context.pipeline_id)
            .and_then(|pipeline_id| self.pipelines.get(&pipeline_id));
        this_pipeline
            .into_iter()
            .chain(self.ancestor_pipelines_of_browsing_context_iter(browsing_context_id))
    }

    /// Create a new browsing context and update the internal bookkeeping.
    #[expect(clippy::too_many_arguments)]
    fn new_browsing_context(
        &mut self,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        parent_pipeline_id: Option<PipelineId>,
        viewport_details: ViewportDetails,
        is_private: bool,
        inherited_secure_context: Option<bool>,
        inherited_upgrade_insecure_navigations_set: HashSet<UpgradeInsecureNavigations>,
    ) {
        debug!("{browsing_context_id}: Creating new browsing context");
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            println!("Adding BrowsingContext for unknown WebView: {webview_id:?}");
            return;
        };

        // Override the viewport details if we have a pending change for that browsing context.
        let viewport_details = webview
            .take_pending_viewport_details(&browsing_context_id)
            .unwrap_or(viewport_details);
        let browsing_context = BrowsingContext::new(
            browsing_context_id,
            webview_id,
            pipeline_id,
            parent_pipeline_id,
            viewport_details,
            is_private,
            inherited_secure_context,
            inherited_upgrade_insecure_navigations_set,
        );
        self.browsing_contexts
            .insert(browsing_context_id, browsing_context);

        // If this context is a nested container, attach it to parent pipeline.
        if let Some(parent_pipeline_id) = parent_pipeline_id &&
            let Some(parent) = self.pipelines.get_mut(&parent_pipeline_id)
        {
            parent.add_child(browsing_context_id);
        }
    }

    /// Handles loading pages, navigation, and granting access to `Paint`.
    #[servo_tracing::instrument(skip_all)]
    fn handle_request(&mut self) {
        #[expect(clippy::large_enum_variant)]
        #[derive(Debug)]
        enum Request {
            PipelineNamespace(PipelineNamespaceRequest),
            Script((WebViewId, PipelineId, ScriptToConstellationMessage)),
            PageProcess(FromScript),
            BackgroundHangMonitor(HangAlert),
            Embedder(EmbedderToConstellationMessage),
            OpenerPolicy(opener_policy::Question),
            ToWorkers(ToWorkers),
            #[cfg_attr(not(feature = "multiprocess"), expect(unused))]
            RemoveProcess(usize),
        }
        if self
            .look_for_left_pages_at
            .is_some_and(|time| time <= Instant::now())
        {
            self.let_go_of_left_pages();
        }
        if (self.look_for_unneeded_processes_at).is_some_and(|time| time <= Instant::now()) {
            self.look_for_unneeded_processes_at = None;
            #[cfg(feature = "multiprocess")]
            self.end_unneeded_processes();
        }
        if self.service_workers.next_time().is_some_and(|time| time <= Instant::now()) {
            self.with_service_workers(|workers, world| workers.look_at_time(world));
        }

        // Get one incoming request.
        // This is one of the few places where `Paint` is
        // allowed to panic. If one of the receiver.recv() calls
        // fails, it is because the matching sender has been
        // reclaimed, but this can't happen in normal execution
        // because the constellation keeps a pointer to the sender,
        // so it should never be reclaimed. A possible scenario in
        // which receiver.recv() fails is if some unsafe code
        // produces undefined behaviour, resulting in the destructor
        // being called. If this happens, there's not much we can do
        // other than panic.
        let mut sel = Select::new();
        sel.recv(&self.to_workers_receiver);
        sel.recv(&self.namespace_receiver);
        sel.recv(&self.script_receiver);
        sel.recv(&self.background_hang_monitor_receiver);
        sel.recv(&self.embedder_to_constellation_receiver);
        sel.recv(&self.page_process_receiver);
        sel.recv(&self.opener_policy_receiver);

        #[cfg(feature = "multiprocess")]
        self.process_manager.register(&mut sel);

        let request = {
            let oper = {
                let _span = profile_traits::trace_span!("handle_request::select").entered();
                let give_up_at = self.early_scripts.iter().map(|early| early.give_up_at).min();
                let worker_time = self.service_workers.next_time();
                let times = (self.look_for_left_pages_at.into_iter())
                    .chain(self.look_for_unneeded_processes_at)
                    .chain(give_up_at);
                match times.chain(worker_time).min() {
                    // Changed for Sanderling: when that time has come, `run` or the next call sees
                    // to it.
                    Some(time) => match sel.select_deadline(time) {
                        Ok(oper) => oper,
                        Err(_) => return,
                    },
                    None => sel.select(),
                }
            };
            let index = oper.index();

            match index {
                0 => match oper.recv(&self.to_workers_receiver) {
                    Ok(message) => Ok(Request::ToWorkers(message)),
                    // Another constellation has them now.
                    Err(_) => {
                        self.to_workers_receiver = crossbeam_channel::never();
                        return;
                    },
                },
                1 => oper
                    .recv(&self.namespace_receiver)
                    .expect("Unexpected script channel panic in constellation")
                    .map(Request::PipelineNamespace),
                2 => oper
                    .recv(&self.script_receiver)
                    .expect("Unexpected script channel panic in constellation")
                    .map(Request::Script),
                3 => oper
                    .recv(&self.background_hang_monitor_receiver)
                    .expect("Unexpected BHM channel panic in constellation")
                    .map(Request::BackgroundHangMonitor),
                4 => Ok(Request::Embedder(
                    oper.recv(&self.embedder_to_constellation_receiver)
                        .expect("Unexpected embedder channel panic in constellation"),
                )),
                5 => oper
                    .recv(&self.page_process_receiver)
                    .expect("The constellation has a sender itself")
                    .map(Request::PageProcess),
                6 => match oper.recv(&self.opener_policy_receiver) {
                    Ok(question) => Ok(Request::OpenerPolicy(question)),
                    // Another constellation answers now.
                    Err(_) => {
                        self.opener_policy_receiver = crossbeam_channel::never();
                        return;
                    },
                },
                _ => {
                    // This can only be a error reading on a closed lifeline receiver.
                    let process_index = index - 7;
                    #[cfg(feature = "multiprocess")]
                    let _ = oper.recv(self.process_manager.receiver_at(process_index));
                    Ok(Request::RemoveProcess(process_index))
                },
            }
        };

        let request = match request {
            Ok(request) => request,
            Err(err) => return error!("Deserialization failed ({}).", err),
        };

        match request {
            Request::ToWorkers(message) => {
                self.with_service_workers(|workers, world| workers.hear(world, message));
            },
            Request::PipelineNamespace(message) => {
                self.handle_request_for_pipeline_namespace(message)
            },
            Request::Embedder(message) => self.handle_request_from_embedder(message),
            Request::OpenerPolicy(question) => self.handle_opener_policy(question),
            Request::Script(message) => {
                self.handle_request_from_script(None, message);
            },
            Request::PageProcess((event_loop, message)) => {
                // Sanderling: a process can only speak for its own pages. It may know of a page
                // before the constellation does.
                let page = self.pipelines.get(&message.1);
                if page.is_some_and(|page| page.event_loop.id() != event_loop) &&
                    !gateway::is_question(&message.2)
                {
                    return warn!("A process has sent a message for the page of another one");
                }
                let may_name_tab = match page {
                    // Worklets name this one, which is no tab.
                    Some(page) => [page.webview_id, TEST_WEBVIEW_ID].contains(&message.0),
                    None => !gateway::is_about_tab(&message.2),
                };
                if !may_name_tab {
                    return warn!("A process has sent a message for the tab of another page");
                }
                let worker = self.service_workers.event_loop_of(message.1);
                if worker.is_some_and(|worker| worker.id() != event_loop) {
                    return warn!("A process has sent a message for the worker of another one");
                }
                if !self.names_own_pages(event_loop, &message) {
                    return warn!("A process has named the page of another one");
                }
                let peer = |port: &MessagePortId| self.message_ports.get(port)?.entangled_with;
                if !self.port_holders.may_send(event_loop, &message.2, peer) {
                    return warn!("A process has named a message port that it has never had");
                }
                if !self.is_question_for(event_loop, message.1, &message.2) {
                    warn!("A process has asked about a page that it cannot know");
                    return gateway::answer_nothing(message.2);
                }
                if let (_, _, ScriptToConstellationMessage::CreateCanvasPaintThread(size, answer)) =
                    message
                {
                    return self.handle_create_canvas_paint_thread_msg(Some(event_loop), size, answer);
                }
                self.handle_request_from_script(Some(event_loop), message);
            },
            Request::BackgroundHangMonitor(message) => {
                self.handle_request_from_background_hang_monitor(message);
            },
            #[cfg(feature = "multiprocess")]
            Request::RemoveProcess(index) => self.remove_process(index),
            #[cfg(not(feature = "multiprocess"))]
            Request::RemoveProcess(_) => {},
        }
    }

    /// Sanderling: call this when a process has ended, or has to. It ends after its last page. If it
    /// still has pages that should be there, it has crashed, and could not say so.
    #[cfg(feature = "multiprocess")]
    fn remove_process(&mut self, index: usize) {
        let event_loop = self.process_manager.remove(index);
        if let Some(owner) = event_loop {
            self.painters_of_processes.remove(&owner);
            self.scripts_of_browser.retain(|_, process| *process != owner);
            self.port_holders.remove_process(owner);
            self.message_port_router_owners.retain(|router, process| {
                let is_kept = *process != Some(owner);
                if !is_kept {
                    self.message_port_routers.remove(router);
                }
                is_kept
            });
            if let Some(canvas_sender) = self.canvas.get() {
                let _ = canvas_sender.send(ConstellationCanvasMsg::RemoveCanvasesOf(owner));
            }
        }
        self.spare_event_loop
            .take_if(|(_, spare)| event_loop == Some(spare.id()));
        self.with_service_workers(|workers, world| {
            workers.process_has_ended(world, |of| Some(of.id()) == event_loop);
        });
        let Some(event_loop) = event_loop else {
            return;
        };
        let (closing, others): (Vec<_>, Vec<_>) = (self.pipelines.values())
            .filter(|page| page.event_loop.id() == event_loop)
            .map(|page| (page.id, page.is_closing))
            .partition(|(_, is_closing)| *is_closing);
        // Nobody misses these.
        for (page, _) in closing {
            self.handle_pipeline_exited(page, PipelineExitSource::all());
        }
        if !others.is_empty() {
            let reason = "The process of this page has ended".to_owned();
            self.handle_panic(Some(event_loop), reason, None);
        }
    }

    /// Sanderling: ends the processes that should have ended by themselves. A script that never ends
    /// keeps its page from hearing that its tab was closed.
    #[cfg(feature = "multiprocess")]
    fn end_unneeded_processes(&mut self) {
        let event_loops = self.event_loops();
        let is_needed = |id| {
            // Pages have them, also those kept for going back, and service workers, and the one
            // that waits for the next site. This function has each once.
            let Some(event_loop) = event_loops.iter().find(|event_loop| event_loop.id() == id)
            else {
                return false;
            };
            let closing = (self.pipelines.values())
                .filter(|page| page.is_closing && page.event_loop.id() == id)
                .count();
            Rc::strong_count(event_loop) - 1 > closing
        };
        let (overdue, next) = self.process_manager.overdue(Instant::now(), is_needed);
        drop(event_loops);
        self.look_for_unneeded_processes_at = next;
        for event_loop in overdue {
            if let Some(index) = self.process_manager.index_of(event_loop) {
                warn!("The process of closed pages did not end, so it is ended");
                self.remove_process(index);
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_request_for_pipeline_namespace(&mut self, request: PipelineNamespaceRequest) {
        let PipelineNamespaceRequest(sender) = request;
        let _ = sender.send(self.next_pipeline_namespace_id());
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_request_from_background_hang_monitor(&self, message: HangAlert) {
        // TODO: In case of a permanent hang being reported, add a "kill script" workflow,
        // via the embedder?
        warn!("Component hang alert: {:?}", message);
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_request_from_embedder(&mut self, message: EmbedderToConstellationMessage) {
        trace_msg_from_embedder!(message, "{message:?}");
        match message {
            EmbedderToConstellationMessage::Exit => {
                self.handle_exit();
            },
            EmbedderToConstellationMessage::SitePermission(webview_id, origin, feature, sender) => {
                // The first scripts of a page can run before it has taken the place of the last one
                // here.
                let is_next = self.webviews.get(&webview_id).is_some_and(|webview| {
                    webview.pending_changes.iter().any(|change| {
                        change.browsing_context_id == webview_id &&
                            (self.pipelines.get(&change.new_pipeline_id))
                                .is_some_and(|pipeline| pipeline.url.origin() == origin)
                    })
                });
                let question = ConstellationToEmbedderMsg::SitePermission(
                    webview_id, origin, feature, sender, is_next,
                );
                self.constellation_to_embedder_proxy.send(question);
            },
            EmbedderToConstellationMessage::AllowNavigationResponse(
                pipeline_id,
                request_id,
                allowed,
            ) => {
                self.handle_allow_navigation_response(pipeline_id, request_id, allowed);
            },
            // Load a new page from a typed url
            // If there is already a pending page (self.pending_changes), it is overridden.
            EmbedderToConstellationMessage::LoadUrl(webview_id, url_request) => {
                let mut load_data = LoadData::new_for_new_unrelated_webview(url_request.url);

                if !url_request.headers.is_empty() {
                    load_data.headers.extend(url_request.headers);
                }

                let ctx_id = BrowsingContextId::from(webview_id);
                let pipeline_id = match self.browsing_contexts.get(&ctx_id) {
                    Some(ctx) => ctx.pipeline_id,
                    None => {
                        return self.load_another_first_page(webview_id, load_data);
                    },
                };
                // Sanderling: the user goes elsewhere now, whatever the page has asked for before.
                self.pending_approval_navigations.remove(&pipeline_id);
                self.loads_by_others.remove(&pipeline_id);
                // Since this is a top-level load, initiated by the embedder, go straight to load_url,
                // bypassing schedule_navigation.
                self.load_url(
                    webview_id,
                    pipeline_id,
                    load_data,
                    NavigationHistoryBehavior::Push,
                    TargetSnapshotParams::default(),
                );
            },
            // Create a new top level browsing context. Will use response_chan to return
            // the browsing context id.
            EmbedderToConstellationMessage::NewWebView(url, opener, new_webview_details) => {
                self.handle_new_top_level_browsing_context(url, opener, new_webview_details);
            },
            // Close a top level browsing context.
            EmbedderToConstellationMessage::CloseWebView(webview_id) => {
                debugging::stop(webview_id);
                self.handle_close_top_level_browsing_context(webview_id);
            },
            EmbedderToConstellationMessage::KeepLeftPagesFor(time) => {
                self.keep_left_pages_for = Some(time);
                self.look_for_left_pages_at = Some(Instant::now());
            },
            EmbedderToConstellationMessage::SetWebViewHasSystemFocus(
                webview_id,
                has_system_focus,
            ) => {
                self.handle_set_has_system_focus(webview_id, has_system_focus);
            },
            EmbedderToConstellationMessage::OpenPrepared(webview_id) => {
                self.handle_open_prepared(webview_id);
            },
            EmbedderToConstellationMessage::SetWebViewLeft(webview_id, is_left) => {
                self.handle_set_webview_left(webview_id, is_left);
            },
            // Handle a forward or back request
            EmbedderToConstellationMessage::TraverseHistory(request) => {
                self.handle_traverse_session_history_msg(request);
            },
            EmbedderToConstellationMessage::ChangeViewportDetails(
                webview_id,
                new_viewport_details,
                size_type,
            ) => {
                self.handle_change_viewport_details_msg(
                    webview_id,
                    new_viewport_details,
                    size_type,
                );
            },
            EmbedderToConstellationMessage::PaintAgain(webview_id) => {
                for pipeline in self.pipelines.values() {
                    if pipeline.webview_id == webview_id {
                        let _ = pipeline
                            .event_loop
                            .send(ScriptThreadMessage::PaintAgain(pipeline.id));
                    }
                }
            },
            EmbedderToConstellationMessage::ThemeChange(webview_id, theme) => {
                self.handle_theme_change(webview_id, theme);
            },
            EmbedderToConstellationMessage::TickAnimation(webview_ids) => {
                self.handle_tick_animation(webview_ids)
            },
            EmbedderToConstellationMessage::NoLongerWaitingOnAsynchronousImageUpdates(
                pipeline_ids,
            ) => self.handle_no_longer_waiting_on_asynchronous_image_updates(pipeline_ids),
            EmbedderToConstellationMessage::WebDriverCommand(command) => {
                self.handle_webdriver_msg(command);
            },
            EmbedderToConstellationMessage::Reload(webview_id) => {
                debugging::note_reload(webview_id);
                self.handle_reload_msg(webview_id);
            },
            EmbedderToConstellationMessage::StopLoading(webview_id) => {
                self.handle_stop_loading_msg(webview_id);
            },
            EmbedderToConstellationMessage::LogEntry(event_loop_id, thread_name, entry) => {
                self.handle_log_entry(event_loop_id, thread_name, entry);
            },
            EmbedderToConstellationMessage::ForwardInputEvent(webview_id, event, hit_test) => {
                self.forward_input_event(webview_id, event, hit_test);
            },
            EmbedderToConstellationMessage::SetHeldModifiers(modifiers) => {
                let held = Modifiers::ALT
                    | Modifiers::CONTROL
                    | Modifiers::META
                    | Modifiers::SHIFT;
                self.active_keyboard_modifiers.remove(held);
                self.active_keyboard_modifiers.insert(modifiers & held);
            },
            EmbedderToConstellationMessage::RefreshCursor(pipeline_id) => {
                self.handle_refresh_cursor(pipeline_id)
            },
            EmbedderToConstellationMessage::ExitFullScreen(webview_id) => {
                self.handle_exit_fullscreen_msg(webview_id);
            },
            EmbedderToConstellationMessage::MediaSessionAction(action) => {
                self.handle_media_session_action_msg(action);
            },
            EmbedderToConstellationMessage::SetWebViewHidden(webview_id, hidden) => {
                self.set_webview_hidden(webview_id, hidden);
            },
            EmbedderToConstellationMessage::SetScrollStates(pipeline_id, scroll_states) => {
                self.handle_set_scroll_states(pipeline_id, scroll_states)
            },
            EmbedderToConstellationMessage::PaintMetric(pipeline_id, paint_metric_event) => {
                self.handle_paint_metric(pipeline_id, paint_metric_event);
            },
            EmbedderToConstellationMessage::EvaluateJavaScript(
                webview_id,
                evaluation_id,
                script,
            ) => {
                self.handle_evaluate_javascript(webview_id, evaluation_id, script);
            },
            EmbedderToConstellationMessage::CreateMemoryReport(sender) => {
                self.mem_profiler_chan.send(ProfilerMsg::Report(sender));
            },
            EmbedderToConstellationMessage::ListProcesses(sender) => {
                let _ = sender.send(self.list_processes());
            },
            EmbedderToConstellationMessage::SendImageKeysForPipeline(pipeline_id, image_keys) => {
                if let Some(pipeline) = self.pipelines.get(&pipeline_id) {
                    if pipeline
                        .event_loop
                        .send(ScriptThreadMessage::SendImageKeysBatch(
                            pipeline_id,
                            image_keys,
                        ))
                        .is_err()
                    {
                        warn!("Could not send image keys to pipeline {:?}", pipeline_id);
                    }
                } else {
                    warn!(
                        "Keys were generated for a pipeline ({:?}) that was
                            closed before the request could be fulfilled.",
                        pipeline_id
                    )
                }
            },
            EmbedderToConstellationMessage::PreferencesUpdated(updates) => {
                // Also those without a page yet.
                for event_loop in self.event_loops() {
                    let _ = event_loop.send(ScriptThreadMessage::PreferencesUpdated(
                        updates
                            .iter()
                            .map(|(name, value)| (String::from(*name), value.clone()))
                            .collect(),
                    ));
                }
            },
            EmbedderToConstellationMessage::SpellingChanged => {
                for event_loop in self.event_loops() {
                    let _ = event_loop.send(ScriptThreadMessage::SpellingChanged);
                }
            },
            EmbedderToConstellationMessage::PrivacyControlTurned => {
                self.with_service_workers(|workers, world| workers.end_idle(world));
            },
            EmbedderToConstellationMessage::RequestScreenshotReadiness(webview_id) => {
                if let Some(webview) = self.webviews.get_mut(&webview_id) {
                    webview.handle_screenshot_readiness_request(
                        &self.browsing_contexts,
                        &self.pipelines,
                    );
                }
            },
            EmbedderToConstellationMessage::EmbedderControlResponse(id, response) => {
                self.handle_embedder_control_response(id, response);
            },
            EmbedderToConstellationMessage::UserContentManagerAction(
                user_content_manager_id,
                action,
            ) => {
                self.handle_user_content_manager_action(user_content_manager_id, action);
            },
            EmbedderToConstellationMessage::UpdatePinchZoomInfos(pipeline_id, pinch_zoom) => {
                self.handle_update_pinch_zoom_infos(pipeline_id, pinch_zoom);
            },
            EmbedderToConstellationMessage::SetAccessibilityActive(webview_id, active) => {
                self.set_accessibility_active(webview_id, active);
            },
            EmbedderToConstellationMessage::ForwardAccessibilityAction(action_request) => {
                self.forward_accessibility_action(action_request);
            },
            EmbedderToConstellationMessage::ClearSessionHistory(webview_id) => {
                self.handle_clear_session_history(webview_id);
            },
            EmbedderToConstellationMessage::SetNetworkOnlineState(online) => {
                self.handle_set_network_online_state(online);
            },
            EmbedderToConstellationMessage::StoreCacheToDisk(sender) => {
                self.public_resource_threads.store_cache_to_disk(sender);
            },
        }
    }

    fn mutate_user_contents_for_manager_id_and_notify_script_threads(
        &mut self,
        user_content_manager_id: UserContentManagerId,
        callback: impl FnOnce(&mut UserContents),
    ) {
        let event_loops = self.event_loops();
        let user_contents = self
            .user_contents_for_manager_id
            .entry(user_content_manager_id)
            .or_default();

        callback(user_contents);

        for event_loop in event_loops {
            let _ = event_loop.send(ScriptThreadMessage::SetUserContents(
                user_content_manager_id,
                user_contents.clone(),
            ));
        }
    }

    fn handle_user_content_manager_action(
        &mut self,
        user_content_manager_id: UserContentManagerId,
        action: UserContentManagerAction,
    ) {
        match action {
            UserContentManagerAction::AddUserScript(user_script)
                if user_script.wanted_now_in().is_some() =>
            {
                // Sanderling: these are not kept, and take the place of nothing.
                let user_contents = UserContents {
                    scripts: vec![user_script],
                    stylesheets: Vec::new(),
                };
                for event_loop in self.event_loops() {
                    let _ = event_loop.send(ScriptThreadMessage::SetUserContents(
                        user_content_manager_id,
                        user_contents.clone(),
                    ));
                }
            },
            UserContentManagerAction::AddUserScript(user_script) => {
                self.mutate_user_contents_for_manager_id_and_notify_script_threads(
                    user_content_manager_id,
                    |user_contents| {
                        user_contents.scripts.push(user_script);
                    },
                );
            },
            UserContentManagerAction::RemoveUserScript(user_script_id) => {
                self.mutate_user_contents_for_manager_id_and_notify_script_threads(
                    user_content_manager_id,
                    |user_contents| {
                        user_contents
                            .scripts
                            .retain(|user_script| user_script.id() != user_script_id);
                    },
                );
            },
            UserContentManagerAction::AddUserStyleSheet(user_stylesheet) => {
                self.mutate_user_contents_for_manager_id_and_notify_script_threads(
                    user_content_manager_id,
                    |user_contents| {
                        user_contents.stylesheets.push(user_stylesheet);
                    },
                );
            },
            UserContentManagerAction::RemoveUserStyleSheet(user_stylesheet_id) => {
                self.mutate_user_contents_for_manager_id_and_notify_script_threads(
                    user_content_manager_id,
                    |user_contents| {
                        user_contents
                            .stylesheets
                            .retain(|user_stylesheet| user_stylesheet.id() != user_stylesheet_id);
                    },
                );
            },
            UserContentManagerAction::DestroyUserContentManager => {
                self.user_contents_for_manager_id
                    .remove(&user_content_manager_id);

                for event_loop in self.event_loops() {
                    let _ = event_loop.send(ScriptThreadMessage::DestroyUserContentManager(
                        user_content_manager_id,
                    ));
                }
            },
        }
    }

    fn send_message_to_all_background_hang_monitors(
        &self,
        message: BackgroundHangMonitorControlMsg,
    ) {
        if let Some(background_monitor_control_sender) = &self.background_monitor_control_sender &&
            let Err(error) = background_monitor_control_sender.send(message.clone())
        {
            error!("Could not send message ({message:?}) to BHM: {error}");
        }
        for event_loop in self.event_loops() {
            event_loop.send_message_to_background_hang_monitor(&message);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_evaluate_javascript(
        &mut self,
        webview_id: WebViewId,
        evaluation_id: JavaScriptEvaluationId,
        script: String,
    ) {
        let browsing_context_id = BrowsingContextId::from(webview_id);
        // Changed for Sanderling: a page tells the embedder itself that it has loaded, which can be
        // before its `ActivateDocument` is read here.
        if self.is_first_page_on_its_way(webview_id) {
            self.early_scripts.push(EarlyScript {
                webview_id,
                evaluation_id,
                script,
                give_up_at: Instant::now() + EARLY_SCRIPT_WAITS_FOR,
            });
            return;
        }
        let Some(pipeline) = self
            .browsing_contexts
            .get(&browsing_context_id)
            .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id))
        else {
            self.handle_finish_javascript_evaluation(
                evaluation_id,
                Err(JavaScriptEvaluationError::InternalError),
            );
            return;
        };

        self.scripts_of_browser
            .insert(evaluation_id, pipeline.event_loop.id());
        if pipeline
            .event_loop
            .send(ScriptThreadMessage::EvaluateJavaScript(
                webview_id,
                pipeline.id,
                evaluation_id,
                script,
            ))
            .is_err()
        {
            self.handle_finish_javascript_evaluation(
                evaluation_id,
                Err(JavaScriptEvaluationError::InternalError),
            );
        }
    }

    /// Sanderling: whether a tab has no page yet, but will get one.
    fn is_first_page_on_its_way(&self, webview_id: WebViewId) -> bool {
        !self
            .browsing_contexts
            .contains_key(&BrowsingContextId::from(webview_id)) &&
            self.webviews.get(&webview_id).is_some_and(|webview| {
                webview
                    .pending_changes
                    .iter()
                    .any(|change| change.browsing_context_id == webview_id)
            })
    }

    /// Sanderling: runs the scripts that came before the first page of their tab, in their order,
    /// once it is there. They fail if it never comes: the tab was closed, its process ended, or
    /// the server does not answer.
    fn run_early_scripts(&mut self) {
        if self.early_scripts.is_empty() {
            return;
        }
        let now = Instant::now();
        for early in std::mem::take(&mut self.early_scripts) {
            if !self.is_first_page_on_its_way(early.webview_id) {
                self.handle_evaluate_javascript(
                    early.webview_id,
                    early.evaluation_id,
                    early.script,
                );
            } else if early.give_up_at <= now {
                self.handle_finish_javascript_evaluation(
                    early.evaluation_id,
                    Err(JavaScriptEvaluationError::WebViewNotReady),
                );
            } else {
                self.early_scripts.push(early);
            }
        }
    }

    /// Sanderling: whether the pages that a load is for and from are of the process that asks for it.
    /// Otherwise it could put a page of its own into another process.
    fn names_own_pages(
        &self,
        event_loop: ScriptEventLoopId,
        (webview, source, message): &(WebViewId, PipelineId, ScriptToConstellationMessage),
    ) -> bool {
        let is_own = |page: PipelineId| {
            let page = self.pipelines.get(&page);
            page.is_none_or(|page| page.event_loop.id() == event_loop)
        };
        let is_in_tab = |page: PipelineId, webview: WebViewId| {
            self.pipelines.get(&page).is_none_or(|page| page.webview_id == webview)
        };
        let has_parent = |frame: &BrowsingContextId, is_right: &dyn Fn(PipelineId) -> bool| {
            let frame = self.browsing_contexts.get(frame);
            frame.is_none_or(|frame| frame.parent_pipeline_id.is_some_and(is_right))
        };
        match message {
            ScriptToConstellationMessage::LoadUrl(load_data, ..) |
            ScriptToConstellationMessage::NavigateWindow(_, load_data, ..) => {
                load_data.creator_pipeline_id.is_none_or(is_own)
            },
            ScriptToConstellationMessage::CreateAuxiliaryWebView(request) => {
                is_own(request.opener_pipeline_id) &&
                    request.load_data.creator_pipeline_id.is_none_or(is_own)
            },
            // The creator can be another page, which has sent the frame somewhere. The parent or
            // the origin choose the process then, and the origin is checked.
            ScriptToConstellationMessage::ScriptNewIFrame(load) => {
                let info = &load.info;
                // A frame or page that is there already would be replaced, and the gateway only
                // knows that the process makes names of this kind.
                is_own(info.parent_pipeline_id) &&
                    is_in_tab(info.parent_pipeline_id, info.webview_id) &&
                    !self.browsing_contexts.contains_key(&info.browsing_context_id) &&
                    !self.pipelines.contains_key(&info.new_pipeline_id)
            },
            ScriptToConstellationMessage::ScriptLoadedURLInIFrame(load) => {
                let parent = load.info.parent_pipeline_id;
                is_own(parent) &&
                    is_in_tab(parent, load.info.webview_id) &&
                    !self.pipelines.contains_key(&load.info.new_pipeline_id) &&
                    has_parent(&load.info.browsing_context_id, &|page| page == parent)
            },
            ScriptToConstellationMessage::RemoveIFrame(frame, _) => has_parent(frame, &is_own),
            ScriptToConstellationMessage::IFrameSizes(sizes) => {
                sizes.iter().all(|size| has_parent(&size.browsing_context_id, &is_own))
            },
            // The page that gets it answers this one, and takes it for the one that has written.
            ScriptToConstellationMessage::PostMessage { source, .. } => is_own(*source),
            ScriptToConstellationMessage::ForwardKeyboardScroll(parent, _) => {
                let page = self.pipelines.get(source);
                page.is_some_and(|page| has_parent(&page.browsing_context_id, &|its| its == *parent))
            },
            // The keys that the user presses go where the focus is.
            ScriptToConstellationMessage::FocusAncestorBrowsingContextsForFocusingSteps(
                Some(frame),
                _,
            ) => has_parent(frame, &|page| page == *source),
            ScriptToConstellationMessage::RefuseFocusOfFrame(_, Some(keeps_focus)) => {
                let keeps_focus = self.browsing_contexts.get(keeps_focus);
                keeps_focus.is_none_or(|frame| frame.webview_id == *webview)
            },
            ScriptToConstellationMessage::TraverseHistory(request) => {
                request.webview_id == *webview
            },
            ScriptToConstellationMessage::MediaSessionEvent(page, _) => is_own(*page),
            // The browser closes the pages of a process that it hears has panicked.
            ScriptToConstellationMessage::LogEntry(process, ..) => {
                process.is_none_or(|process| process == event_loop)
            },
            ScriptToConstellationMessage::FinishJavaScriptEvaluation(id, _) => {
                self.scripts_of_browser.get(id) == Some(&event_loop)
            },
            _ => true,
        }
    }

    /// Whether a process may ask this, if it is a question (`gateway::is_question`). It can be in
    /// the name of the page of another process, and about one, but only of those in a browsing
    /// context group where it has a page itself: the others are not to be found by any script.
    fn is_question_for(
        &self,
        event_loop: ScriptEventLoopId,
        source: PipelineId,
        message: &ScriptToConstellationMessage,
    ) -> bool {
        if !gateway::is_question(message) {
            return true;
        }
        let about = match message {
            ScriptToConstellationMessage::GetBrowsingContextInfo(page, _) |
            ScriptToConstellationMessage::GetDocumentOrigin(page, _) |
            ScriptToConstellationMessage::GetDocumentOriginDetails(page, _) |
            ScriptToConstellationMessage::IsCurrentlyFullyActive(page, _) => *page,
            // These name a browsing context, which has to be in the group of `source`.
            _ => source,
        };
        [source, about].into_iter().all(|page| {
            let Some(page) = self.pipelines.get(&page) else {
                return true;
            };
            page.event_loop.id() == event_loop ||
                self.pipelines.values().any(|own| {
                    own.event_loop.id() == event_loop && Rc::ptr_eq(&own.group, &page.group)
                })
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_request_from_script(
        &mut self,
        process: Option<ScriptEventLoopId>,
        message: (WebViewId, PipelineId, ScriptToConstellationMessage),
    ) {
        let (webview_id, source_pipeline_id, content) = message;
        trace_script_msg!(content, "{source_pipeline_id}: {content:?}");

        match content {
            ScriptToConstellationMessage::CompleteMessagePortTransfer(router_id, ports) => {
                // The receiving process completes the transfer into its own router. The ports keep
                // the namespace of whoever first created them, so they are not namespace-checked;
                // only the router is, and `PortHolders` has seen that the process was given them.
                if !self.owns_message_router(&router_id, process) {
                    return warn!("Rejected transfer completion into a router the sender does not own.");
                }
                self.handle_complete_message_port_transfer(router_id, ports);
            },
            ScriptToConstellationMessage::MessagePortTransferResult(
                router_id,
                succeeded,
                failed,
            ) => {
                if let Some(router_id) = router_id &&
                    !self.owns_message_router(&router_id, process)
                {
                    return warn!("Rejected transfer result for a router the sender does not own.");
                }
                self.handle_message_port_transfer_completed(router_id, succeeded);
                self.handle_message_port_transfer_failed(failed);
            },
            ScriptToConstellationMessage::RerouteMessagePort(port_id, task) => {
                self.handle_reroute_messageport(port_id, task);
            },
            ScriptToConstellationMessage::MessagePortShipped(port_id) => {
                self.handle_messageport_shipped(port_id);
            },
            ScriptToConstellationMessage::NewMessagePortRouter(router_id, callback) => {
                // Nobody may replace an existing router: a duplicate is refused before the registry
                // changes, so the first owner's callback is kept. Workers have namespaces of their
                // own, so the number of a router does not say which process made it.
                if self.message_port_router_owners.contains_key(&router_id) {
                    return warn!("Rejected re-registering an existing message-port router.");
                }
                self.message_port_router_owners
                    .insert(router_id, process);
                self.handle_new_messageport_router(router_id, callback);
            },
            ScriptToConstellationMessage::RemoveMessagePortRouter(router_id) => {
                if !self.owns_message_router(&router_id, process) {
                    return warn!("Rejected removal of a router the sender does not own.");
                }
                self.message_port_router_owners.remove(&router_id);
                self.handle_remove_messageport_router(router_id);
            },
            ScriptToConstellationMessage::NewMessagePort(router_id, port_id) => {
                // The router must be the sender's, and the port must be new.
                if !self.owns_message_router(&router_id, process) ||
                    self.message_ports.contains_key(&port_id)
                {
                    return warn!("Rejected a new port for a router the sender does not own.");
                }
                self.handle_new_messageport(router_id, port_id);
                if let Some(process) = process {
                    self.port_holders.add(port_id, process);
                }
            },
            ScriptToConstellationMessage::EntanglePorts(port1, port2) => {
                self.handle_entangle_messageports(port1, port2);
            },
            ScriptToConstellationMessage::DisentanglePorts(port1, port2) => {
                self.handle_disentangle_messageports(port1, port2);
            },
            ScriptToConstellationMessage::NewBroadcastChannelRouter(
                router_id,
                response_sender,
                origin,
            ) => {
                if self
                    .check_origin_against_pipeline(&source_pipeline_id, &origin)
                    .is_err()
                {
                    return warn!("Attempt to add broadcast router from an unexpected origin.");
                }
                // Refuse a duplicate before the registry changes, keeping the first owner's
                // callback.
                if self.broadcast_channel_router_owners.contains_key(&router_id) {
                    return warn!("Rejected re-registering an existing broadcast router.");
                }
                self.broadcast_channel_router_owners
                    .insert(router_id, source_pipeline_id.namespace_id);
                self.broadcast_channels
                    .new_broadcast_channel_router(router_id, response_sender);
            },
            ScriptToConstellationMessage::NewBroadcastChannelNameInRouter(
                router_id,
                channel_name,
                origin,
            ) => {
                if self
                    .check_origin_against_pipeline(&source_pipeline_id, &origin)
                    .is_err()
                {
                    return warn!("Attempt to add channel name from an unexpected origin.");
                }
                if !self.owns_broadcast_router(&router_id, &source_pipeline_id) {
                    return warn!("Rejected a channel name for a router the sender does not own.");
                }
                self.broadcast_channels
                    .new_broadcast_channel_name_in_router(router_id, channel_name, origin);
            },
            ScriptToConstellationMessage::RemoveBroadcastChannelNameInRouter(
                router_id,
                channel_name,
                origin,
            ) => {
                if self
                    .check_origin_against_pipeline(&source_pipeline_id, &origin)
                    .is_err()
                {
                    return warn!("Attempt to remove channel name from an unexpected origin.");
                }
                if !self.owns_broadcast_router(&router_id, &source_pipeline_id) {
                    return warn!("Rejected removing a channel name for a router the sender does not own.");
                }
                self.broadcast_channels
                    .remove_broadcast_channel_name_in_router(router_id, channel_name, origin);
            },
            ScriptToConstellationMessage::RemoveBroadcastChannelRouter(router_id, origin) => {
                if self
                    .check_origin_against_pipeline(&source_pipeline_id, &origin)
                    .is_err()
                {
                    return warn!("Attempt to remove broadcast router from an unexpected origin.");
                }
                if !self.owns_broadcast_router(&router_id, &source_pipeline_id) {
                    return warn!("Rejected removal of a broadcast router the sender does not own.");
                }
                self.broadcast_channel_router_owners.remove(&router_id);
                self.broadcast_channels
                    .remove_broadcast_channel_router(router_id);
            },
            ScriptToConstellationMessage::ScheduleBroadcast(router_id, message) => {
                if self
                    .check_origin_against_pipeline(&source_pipeline_id, &message.origin)
                    .is_err()
                {
                    return warn!(
                        "Attempt to schedule broadcast from an origin not matching the origin of the msg."
                    );
                }
                if !self.owns_broadcast_router(&router_id, &source_pipeline_id) {
                    return warn!("Rejected a broadcast through a router the sender does not own.");
                }
                self.broadcast_channels
                    .schedule_broadcast(router_id, message);
            },
            ScriptToConstellationMessage::PipelineExited => {
                self.handle_pipeline_exited(source_pipeline_id, PipelineExitSource::Constellation);
            },
            ScriptToConstellationMessage::EditedByUser => {
                if let Some(pipeline) = self.pipelines.get_mut(&source_pipeline_id) {
                    pipeline.is_edited = true;
                }
            },
            ScriptToConstellationMessage::LeftAt(x, y) => {
                if let Some(pipeline) = self.pipelines.get_mut(&source_pipeline_id) {
                    pipeline.load_data.scroll_to = Some((x, y));
                }
            },
            ScriptToConstellationMessage::DiscardDocument => {
                self.handle_discard_document(webview_id, source_pipeline_id);
            },
            ScriptToConstellationMessage::DiscardTopLevelBrowsingContext => {
                self.handle_close_top_level_browsing_context(webview_id);
            },
            ScriptToConstellationMessage::ScriptLoadedURLInIFrame(load_info) => {
                self.handle_script_loaded_url_in_iframe_msg(load_info);
            },
            ScriptToConstellationMessage::ScriptNewIFrame(load_info) => {
                self.handle_script_new_iframe(load_info);
            },
            ScriptToConstellationMessage::CreateAuxiliaryWebView(load_info) => {
                self.handle_script_new_auxiliary(load_info);
            },
            ScriptToConstellationMessage::ChangeRunningAnimationsState(animation_state) => {
                self.handle_change_running_animations_state(source_pipeline_id, animation_state)
            },
            ScriptToConstellationMessage::RegisterWorkerAnimationFrameProvider(
                worker_id,
                sender,
            ) => self.handle_register_worker_animation_frame_provider(
                webview_id,
                source_pipeline_id,
                worker_id,
                sender,
            ),
            ScriptToConstellationMessage::UnregisterWorkerAnimationFrameProvider(worker_id) => {
                self.handle_unregister_worker_animation_frame_provider(worker_id)
            },
            ScriptToConstellationMessage::ChangeWorkerAnimationFrameProviderState(
                worker_id,
                active,
            ) => self.handle_change_worker_animation_frame_provider_state(
                source_pipeline_id,
                worker_id,
                active,
            ),
            // Ask the embedder for permission to load a new page.
            ScriptToConstellationMessage::LoadUrl(
                load_data,
                history_handling,
                target_snapshot_params,
            ) => {
                // Sanderling: this is a page whose address leads to another site.
                if let Some(redirect) = page_redirects::take(source_pipeline_id) {
                    return self.follow_redirect(webview_id, source_pipeline_id, redirect);
                }
                self.schedule_navigation(
                    webview_id,
                    source_pipeline_id,
                    load_data,
                    history_handling,
                    target_snapshot_params,
                );
            },
            ScriptToConstellationMessage::NavigateWindow(window, load_data, history, was_used) => {
                if self.may_navigate(source_pipeline_id, window, &load_data.url, was_used) {
                    self.send_window_elsewhere(window, load_data, history);
                } else {
                    warn!("{source_pipeline_id}: May not send {window} elsewhere");
                }
            },
            ScriptToConstellationMessage::LeavesForOther(history, window) => {
                let Some(mut load_data) = self.loads_by_others.remove(&source_pipeline_id) else {
                    return;
                };
                let window = self.check_leaving_window(source_pipeline_id, window);
                load_data.creation_sandboxing_flag_set = window.creation_sandboxing_flag_set;
                load_data.inherited_secure_context = window.inherited_secure_context;
                load_data.has_trustworthy_ancestor_origin = window.has_trustworthy_ancestor_origin;
                self.schedule_navigation(
                    webview_id,
                    source_pipeline_id,
                    load_data,
                    history,
                    window.target_snapshot_params,
                );
            },
            // Sanderling: the gateway answers these. A process that all sites share has none, and
            // whoever asks sees that the channel is closed.
            ScriptToConstellationMessage::StoreMachineCode(..) |
            ScriptToConstellationMessage::GetMachineCode(..) => {},
            ScriptToConstellationMessage::AbortLoadUrl => {
                self.handle_abort_load_url_msg(webview_id, source_pipeline_id);
            },
            ScriptToConstellationMessage::LoadFinished {
                aborted,
                initial_about_blank,
            } => self.handle_load_finished_message(
                webview_id,
                source_pipeline_id,
                aborted,
                initial_about_blank,
            ),
            // Handle navigating to a fragment
            // Changed for Sanderling: a fragment is an entry of its own without data, as if the page
            // had pushed one. So the entry before keeps its state.
            ScriptToConstellationMessage::NavigatedToFragment(state_id, url, handling, id, state) => {
                if handling == NavigationHistoryBehavior::Replace {
                    self.handle_replace_history_state_msg(
                        source_pipeline_id,
                        state_id,
                        url,
                        id,
                        state,
                    );
                } else {
                    self.handle_push_history_state_msg(source_pipeline_id, state_id, url, id, state);
                }
            },
            // Handle a forward or back request
            ScriptToConstellationMessage::TraverseHistory(request) => {
                self.handle_traverse_session_history_msg(request);
            },
            // Handle a push history state request.
            ScriptToConstellationMessage::PushHistoryState(state_id, url, id, state) => {
                self.handle_push_history_state_msg(source_pipeline_id, state_id, url, id, state);
            },
            ScriptToConstellationMessage::ReplaceHistoryState(state_id, url, id, state) => {
                self.handle_replace_history_state_msg(source_pipeline_id, state_id, url, id, state);
            },
            ScriptToConstellationMessage::GetNavigationEntries(answer) => {
                let entries = self.history_of_page(source_pipeline_id).and_then(
                    |(browsing_context_id, history)| history.navigation_entries(browsing_context_id),
                );
                let _ = answer.send(entries);
            },
            ScriptToConstellationMessage::SetNavigationState(id, state) => {
                if let Some((context_id, history)) = self.history_of_page(source_pipeline_id) {
                    history.set_navigation_state(context_id, id, state);
                }
            },
            ScriptToConstellationMessage::TraverseToNavigationEntry(key, answer) => {
                let way = self
                    .history_of_page(source_pipeline_id)
                    .and_then(|(context_id, history)| history.way_to(context_id, key));
                let _ = answer.send(way.is_some());
                if let Some(way) = way &&
                    way != 0
                {
                    let steps = way.unsigned_abs();
                    self.handle_traverse_session_history_msg(SessionHistoryTraversalRequest::new(
                        webview_id,
                        if way < 0 {
                            TraversalDirection::Back(steps)
                        } else {
                            TraversalDirection::Forward(steps)
                        },
                        HistoryTraversalSource::Script,
                    ));
                }
            },
            // Handle a joint session history length request.
            ScriptToConstellationMessage::JointSessionHistoryLength(response_sender) => {
                self.handle_joint_session_history_length(webview_id, response_sender);
            },
            // Notification that the new document is ready to become active
            ScriptToConstellationMessage::ActivateDocument => {
                self.handle_activate_document_msg(webview_id, source_pipeline_id);
            },
            // Update pipeline url after redirections
            ScriptToConstellationMessage::SetFinalUrl(final_url) => {
                // The script may have finished loading after we already started shutting down.
                if let Some(ref mut pipeline) = self.pipelines.get_mut(&source_pipeline_id) {
                    pipeline.url = final_url;
                } else {
                    warn!("constellation got set final url message for dead pipeline");
                }
            },
            ScriptToConstellationMessage::PostMessage {
                target: browsing_context_id,
                source: source_pipeline_id,
                target_origin: origin,
                source_origin,
                data,
            } => {
                if !self.is_in_group_of(source_pipeline_id, browsing_context_id) {
                    return debug!("{browsing_context_id}: PostMessage from another group");
                }
                self.handle_post_message_msg(
                    browsing_context_id,
                    source_pipeline_id,
                    origin,
                    source_origin,
                    data,
                );
            },
            ScriptToConstellationMessage::FocusAncestorBrowsingContextsForFocusingSteps(
                focused_child_browsing_context_id,
                sequence,
            ) => {
                self.handle_focus_ancestor_browsing_contexts_for_focusing_steps(
                    source_pipeline_id,
                    focused_child_browsing_context_id,
                    sequence,
                );
            },
            ScriptToConstellationMessage::InputEventsHandled(outcomes) => {
                self.constellation_to_embedder_proxy.send(
                    ConstellationToEmbedderMsg::InputEventsHandled(webview_id, outcomes),
                );
            },
            ScriptToConstellationMessage::RefuseFocusOfFrame(refused, keeps_focus) => {
                self.handle_refuse_focus_of_frame(source_pipeline_id, refused, keeps_focus);
            },
            ScriptToConstellationMessage::FocusRemoteBrowsingContext(
                focused_browsing_context_id,
                remote_focus_operation,
            ) => {
                if !self.is_in_group_of(source_pipeline_id, focused_browsing_context_id) {
                    return debug!("{focused_browsing_context_id}: Focus from another group");
                }
                self.handle_focus_remote_browsing_context(
                    focused_browsing_context_id,
                    remote_focus_operation,
                );
            },
            ScriptToConstellationMessage::RemoveIFrame(browsing_context_id, response_sender) => {
                let removed_pipeline_ids =
                    self.handle_remove_iframe_msg(webview_id, browsing_context_id);
                if let Err(e) = response_sender.send(removed_pipeline_ids) {
                    warn!("Error replying to remove iframe ({})", e);
                }
            },
            ScriptToConstellationMessage::CreateCanvasPaintThread(size, response_sender) => {
                self.handle_create_canvas_paint_thread_msg(None, size, response_sender)
            },
            ScriptToConstellationMessage::LogEntry(event_loop_id, thread_name, entry) => {
                self.handle_log_entry(event_loop_id, thread_name, entry);
            },
            ScriptToConstellationMessage::GetBrowsingContextInfo(pipeline_id, response_sender) => {
                let result = self
                    .pipelines
                    .get(&pipeline_id)
                    .and_then(|pipeline| self.browsing_contexts.get(&pipeline.browsing_context_id))
                    .map(|ctx| (ctx.id, ctx.parent_pipeline_id));
                if let Err(e) = response_sender.send(result) {
                    warn!(
                        "Sending reply to get browsing context info failed ({:?}).",
                        e
                    );
                }
            },
            ScriptToConstellationMessage::GetTopForBrowsingContext(
                browsing_context_id,
                response_sender,
            ) => {
                let result = self
                    .browsing_contexts
                    .get(&browsing_context_id)
                    .filter(|_| self.is_in_group_of(source_pipeline_id, browsing_context_id))
                    .map(|bc| bc.webview_id);
                if let Err(e) = response_sender.send(result) {
                    warn!(
                        "Sending reply to get top for browsing context info failed ({:?}).",
                        e
                    );
                }
            },
            ScriptToConstellationMessage::GetIsClosed(browsing_context_id, response_sender) => {
                let _ = response_sender
                    .send(!self.is_in_group_of(source_pipeline_id, browsing_context_id));
            },
            ScriptToConstellationMessage::CloseWindow(browsing_context_id) => {
                if !self.is_in_group_of(source_pipeline_id, browsing_context_id) {
                    return;
                }
                self.handle_close_window(webview_id, browsing_context_id);
            },
            ScriptToConstellationMessage::GetChildBrowsingContextCount(
                browsing_context_id,
                response_sender,
            ) => {
                let count = self
                    .browsing_contexts
                    .get(&browsing_context_id)
                    .filter(|_| self.is_in_group_of(source_pipeline_id, browsing_context_id))
                    .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id))
                    .map(|pipeline| pipeline.children.len())
                    .unwrap_or_default();
                if let Err(error) = response_sender.send(count) {
                    warn!("Sending reply to get child browsing context count failed ({error:?}).",);
                }
            },

            ScriptToConstellationMessage::GetChildBrowsingContextId(
                browsing_context_id,
                index,
                response_sender,
            ) => {
                let result = self
                    .browsing_contexts
                    .get(&browsing_context_id)
                    .filter(|_| self.is_in_group_of(source_pipeline_id, browsing_context_id))
                    .and_then(|bc| self.pipelines.get(&bc.pipeline_id))
                    .and_then(|pipeline| pipeline.children.get(index))
                    .copied();
                if let Err(error) = response_sender.send(result) {
                    warn!("Sending reply to get child browsing context ID failed ({error:?}).",);
                }
            },
            ScriptToConstellationMessage::IsCurrentlyFullyActive(pipeline_id, response_sender) => {
                if let Err(error) = response_sender
                    .send(self.get_activity(pipeline_id) == DocumentActivity::FullyActive)
                {
                    warn!("Sending reply to get document activity failed ({error:?}).");
                }
            },
            ScriptToConstellationMessage::GetDocumentOrigin(pipeline_id, response_sender) => {
                self.send_message_to_pipeline(
                    pipeline_id,
                    ScriptThreadMessage::GetDocumentOrigin(pipeline_id, response_sender),
                    "Document origin retrieval after closure",
                );
            },
            ScriptToConstellationMessage::GetDocumentOriginDetails(
                pipeline_id,
                response_sender,
            ) => {
                // Changed for Sanderling: this asked the other process, and two that asked about each
                // other's pages at once waited forever.
                let details = self.pipelines.get(&pipeline_id).map(Pipeline::origin_details);
                if let Err(error) = response_sender.send(details) {
                    warn!("Sending reply to get document origins failed ({error:?}).");
                }
            },
            ScriptToConstellationMessage::DocumentOriginDetails(origin, ancestors) => {
                if let Some(pipeline) = self.pipelines.get_mut(&source_pipeline_id) {
                    pipeline.origin_details = Some((origin, ancestors));
                }
            },
            ScriptToConstellationMessage::ServiceWorker(origin, _, message) => {
                self.with_service_workers(|workers, world| {
                    workers.hear_script(world, source_pipeline_id, origin, *message)
                });
            },
            ScriptToConstellationMessage::RegisterInterest(interest) => {
                self.pipeline_interests
                    .entry(interest)
                    .or_default()
                    .insert(source_pipeline_id);
            },
            ScriptToConstellationMessage::UnregisterInterest(interest) => {
                if let Some(set) = self.pipeline_interests.get_mut(&interest) {
                    set.remove(&source_pipeline_id);
                    if set.is_empty() {
                        self.pipeline_interests.remove(&interest);
                    }
                }
            },
            ScriptToConstellationMessage::BroadcastStorageEvent(
                storage,
                url,
                key,
                old_value,
                new_value,
            ) => {
                self.handle_broadcast_storage_event(
                    source_pipeline_id,
                    storage,
                    url,
                    key,
                    old_value,
                    new_value,
                );
            },
            ScriptToConstellationMessage::MediaSessionEvent(pipeline_id, event) => {
                // Unlikely at this point, but we may receive events coming from
                // different media sessions, so we set the active media session based
                // on Playing events.
                // The last media session claiming to be in playing state is set to
                // the active media session.
                // Events coming from inactive media sessions are discarded.
                if self.active_media_session.is_some() &&
                    let MediaSessionEvent::PlaybackStateChange(ref state) = event &&
                    !matches!(
                        state,
                        MediaSessionPlaybackState::Playing | MediaSessionPlaybackState::Paused
                    )
                {
                    return;
                };
                self.active_media_session = Some(pipeline_id);
                self.constellation_to_embedder_proxy.send(
                    ConstellationToEmbedderMsg::MediaSessionEvent(webview_id, event),
                );
            },
            #[cfg(feature = "webgpu")]
            ScriptToConstellationMessage::RequestAdapter(response_sender, options, ids) => self
                .handle_wgpu_request(
                    webview_id,
                    source_pipeline_id,
                    ScriptToConstellationMessage::RequestAdapter(response_sender, options, ids),
                ),
            #[cfg(feature = "webgpu")]
            ScriptToConstellationMessage::GetWebGPUChan(response_sender) => self
                .handle_wgpu_request(
                    webview_id,
                    source_pipeline_id,
                    ScriptToConstellationMessage::GetWebGPUChan(response_sender),
                ),
            ScriptToConstellationMessage::TitleChanged(pipeline_id, title) => {
                if pipeline_id != source_pipeline_id {
                    return warn!("{source_pipeline_id}: Rejected title for {pipeline_id}");
                }
                let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) else {
                    return;
                };
                pipeline.title = title.clone().unwrap_or_default();
                // Sanderling: a page that the tab has left names it no longer, even if a script of
                // it still runs. One that is shown again sends its title again.
                let (webview_id, browsing_context_id) =
                    (pipeline.webview_id, pipeline.browsing_context_id);
                let is_shown = webview_id == browsing_context_id &&
                    self.browsing_contexts
                        .get(&browsing_context_id)
                        .is_some_and(|context| context.pipeline_id == pipeline_id);
                if is_shown {
                    self.embedder_proxy
                        .send(EmbedderMsg::ChangePageTitle(webview_id, title));
                }
            },
            ScriptToConstellationMessage::IFrameSizes(iframe_sizes) => {
                self.handle_iframe_size_msg(webview_id, iframe_sizes)
            },
            ScriptToConstellationMessage::ReportMemory(sender) => {
                // get memory report and send it back.
                self.mem_profiler_chan
                    .send(mem::ProfilerMsg::Report(sender));
            },
            ScriptToConstellationMessage::FinishJavaScriptEvaluation(evaluation_id, result) => {
                self.handle_finish_javascript_evaluation(evaluation_id, result)
            },
            ScriptToConstellationMessage::ForwardKeyboardScroll(pipeline_id, scroll) => {
                if let Some(pipeline) = self.pipelines.get(&pipeline_id) &&
                    let Err(error) =
                        pipeline
                            .event_loop
                            .send(ScriptThreadMessage::ForwardKeyboardScroll(
                                pipeline_id,
                                scroll,
                            ))
                {
                    warn!("Could not forward {scroll:?} to {pipeline_id}: {error:?}");
                }
            },
            ScriptToConstellationMessage::RespondToScreenshotReadinessRequest(response) => {
                if let Some(webview) = self.webviews.get_mut(&webview_id) {
                    webview.handle_screenshot_readiness_response(
                        source_pipeline_id,
                        response,
                        &self.paint_proxy,
                    );
                }
            },
            ScriptToConstellationMessage::TriggerGarbageCollection => {
                for event_loop in self.event_loops() {
                    let _ = event_loop.send(ScriptThreadMessage::TriggerGarbageCollection);
                }
            },
            ScriptToConstellationMessage::WebLocks(origin, client, message) => {
                self.web_locks
                    .handle(source_pipeline_id, origin, client, message);
            },
            ScriptToConstellationMessage::KeepScreenOn(is_kept) => {
                self.keep_screen_on(source_pipeline_id, is_kept);
            },
            ScriptToConstellationMessage::AddTupleToUpgradeInsecureNavigationsSet(tuple) => {
                let browsing_context_id = match self.pipelines.get(&source_pipeline_id) {
                    Some(pipeline) => pipeline.browsing_context_id,
                    None => {
                        warn!(
                            "{}: AddTupleToUpgradeInsecureNavigationsSet after closure",
                            source_pipeline_id
                        );
                        return;
                    },
                };
                let upgrade_insecure_navigations_set =
                    match self.browsing_contexts.get_mut(&browsing_context_id) {
                        Some(ctx) => &mut ctx.upgrade_insecure_navigations_set,
                        None => {
                            warn!(
                                "{}: AddTupleToUpgradeInsecureNavigationsSet in closed {}",
                                source_pipeline_id, browsing_context_id,
                            );
                            return;
                        },
                    };

                upgrade_insecure_navigations_set.insert(tuple);
            },
        }
    }

    /// Check the origin of a message against that of the pipeline it came from.
    /// Note: this is still limited as a security check,
    /// see <https://github.com/servo/servo/issues/11722>
    fn check_origin_against_pipeline(
        &self,
        pipeline_id: &PipelineId,
        origin: &ImmutableOrigin,
    ) -> Result<(), ()> {
        let pipeline_origin = match self.pipelines.get(pipeline_id) {
            // Sanderling: not the address that was asked for, which can redirect to another origin.
            Some(pipeline) => pipeline.url.origin(),
            None => {
                warn!("Received message from closed or unknown pipeline.");
                return Err(());
            },
        };
        if &pipeline_origin == origin {
            return Ok(());
        }
        Err(())
    }

    /// Whether this process registered this message-port router. Only it may act on it.
    fn owns_message_router(
        &self,
        router: &MessagePortRouterId,
        process: Option<ScriptEventLoopId>,
    ) -> bool {
        self.message_port_router_owners.get(router) == Some(&process)
    }

    /// Whether the process that sent `source` registered this broadcast-channel router.
    fn owns_broadcast_router(&self, router: &BroadcastChannelRouterId, source: &PipelineId) -> bool {
        self.broadcast_channel_router_owners.get(router).copied() == Some(source.namespace_id)
    }

    /// Returns `None` on every failure path, so callers can always reply to script.
    #[cfg(feature = "webgpu")]
    fn webgpu_chan_for_pipeline(
        &self,
        source_pipeline_id: PipelineId,
    ) -> Option<WebGPU> {
        let Some(source_pipeline) = self.pipelines.get(&source_pipeline_id) else {
            warn!("{source_pipeline_id}: ScriptMsg from closed pipeline");
            return None;
        };
        // Only if it is switched on.
        if !servo_config::pref!(dom_webgpu_enabled) {
            return None;
        }
        // Sanderling: pages that share a script thread share a process with WebGPU, see
        // `webgpu::apart`.
        source_pipeline.event_loop.webgpu(
            &self.paint_proxy.cross_process_paint_api,
            &self.webrender_external_image_id_manager,
            &self.canvas_fronts,
        )
    }

    #[servo_tracing::instrument(skip_all)]
    #[cfg(feature = "webgpu")]
    fn handle_wgpu_request(
        &mut self,
        webview_id: WebViewId,
        source_pipeline_id: PipelineId,
        request: ScriptToConstellationMessage,
    ) {
        let webgpu_chan = self.webgpu_chan_for_pipeline(source_pipeline_id);
        match request {
            ScriptToConstellationMessage::RequestAdapter(response_sender, options, adapter_id) => {
                if webgpu_chan.is_none() {
                    if let Err(e) = response_sender.send(None) {
                        warn!("Failed to send request adapter message: {}", e)
                    }
                } else if let Some(pipeline) = self.pipelines.get(&source_pipeline_id) {
                    pipeline.event_loop.send_to_webgpu(WebGPURequest::RequestAdapter {
                        sender: response_sender,
                        options,
                        adapter_id,
                    });
                }
            },
            ScriptToConstellationMessage::GetWebGPUChan(response_sender) => {
                if response_sender.send(webgpu_chan).is_err() {
                    warn!(
                        "{}: Failed to send WebGPU channel to pipeline",
                        source_pipeline_id
                    )
                }
            },
            _ => warn!("Wrong message type in handle_wgpu_request"),
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_message_port_transfer_completed(
        &mut self,
        router_id: Option<MessagePortRouterId>,
        ports: Vec<MessagePortId>,
    ) {
        let Some(router_id) = router_id else {
            if !ports.is_empty() {
                warn!(
                    "Constellation unable to process port transfer successes, since no router id was received"
                );
            }
            return;
        };
        for port_id in ports.into_iter() {
            let mut entry = match self.message_ports.entry(port_id) {
                Entry::Vacant(_) => {
                    warn!(
                        "Constellation received a port transfer completed msg for unknown messageport {port_id:?}",
                    );
                    continue;
                },
                Entry::Occupied(entry) => entry,
            };
            match entry.get().state {
                TransferState::CompletionInProgress(expected_router_id) => {
                    // Here, the transfer was normally completed.

                    if expected_router_id != router_id {
                        return warn!(
                            "Transfer completed by an unexpected router: {:?}",
                            router_id
                        );
                    }
                    // Update the state to managed.
                    let new_info = MessagePortInfo {
                        state: TransferState::Managed(router_id),
                        entangled_with: entry.get().entangled_with,
                    };
                    entry.insert(new_info);
                },
                _ => warn!("Constellation received unexpected port transfer completed message"),
            }
        }
    }

    fn handle_message_port_transfer_failed(
        &mut self,
        ports: FxHashMap<MessagePortId, PortTransferInfo>,
    ) {
        for (port_id, mut transfer_info) in ports.into_iter() {
            let Some(entry) = self.message_ports.remove(&port_id) else {
                warn!(
                    "Constellation received a port transfer completed msg for unknown messageport {port_id:?}",
                );
                continue;
            };
            let new_info = match entry.state {
                TransferState::CompletionFailed(mut current_buffer) => {
                    // The transfer failed,
                    // and now the global has returned us the buffer we previously sent.
                    // So the next update is back to a "normal" transfer in progress.

                    // Tasks in the previous buffer are older,
                    // hence need to be added to the front of the current one.
                    while let Some(task) = transfer_info.port_message_queue.pop_back() {
                        current_buffer.push_front(task);
                    }
                    // Update the state to transfer-in-progress.
                    MessagePortInfo {
                        state: TransferState::TransferInProgress(current_buffer),
                        entangled_with: entry.entangled_with,
                    }
                },
                TransferState::CompletionRequested(target_router_id, mut current_buffer) => {
                    // Here, before the global who failed the last transfer could return us the buffer,
                    // another global already sent us a request to complete a new transfer.
                    // So we use the returned buffer to update
                    // the current-buffer(of new incoming messages),
                    // and we send everything to the global
                    // who is waiting for completion of the current transfer.

                    // Tasks in the previous buffer are older,
                    // hence need to be added to the front of the current one.
                    while let Some(task) = transfer_info.port_message_queue.pop_back() {
                        current_buffer.push_front(task);
                    }
                    self.port_holders.give_all(
                        &current_buffer,
                        self.message_port_router_owners.get(&target_router_id),
                    );
                    // Forward the buffered message-queue to complete the current transfer.
                    if let Some(ipc_sender) = self.message_port_routers.get(&target_router_id) {
                        if ipc_sender
                            .send(MessagePortMsg::CompletePendingTransfer(
                                port_id,
                                PortTransferInfo {
                                    port_message_queue: current_buffer,
                                    disentangled: entry.entangled_with.is_none(),
                                },
                            ))
                            .is_err()
                        {
                            warn!("Constellation failed to send complete port transfer response.");
                        }
                    } else {
                        warn!("No message-port sender for {:?}", target_router_id);
                    }

                    // Update the state to completion-in-progress.
                    MessagePortInfo {
                        state: TransferState::CompletionInProgress(target_router_id),
                        entangled_with: entry.entangled_with,
                    }
                },
                _ => {
                    warn!("Unexpected port transfer failed message received");
                    continue;
                },
            };
            self.message_ports.insert(port_id, new_info);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_complete_message_port_transfer(
        &mut self,
        router_id: MessagePortRouterId,
        ports: Vec<MessagePortId>,
    ) {
        let mut response = FxHashMap::default();
        for port_id in ports.into_iter() {
            let Some(entry) = self.message_ports.remove(&port_id) else {
                warn!(
                    "Constellation asked to complete transfer for unknown messageport {port_id:?}",
                );
                continue;
            };
            let new_info = match entry.state {
                TransferState::TransferInProgress(buffer) => {
                    self.port_holders
                        .give_all(&buffer, self.message_port_router_owners.get(&router_id));
                    response.insert(
                        port_id,
                        PortTransferInfo {
                            port_message_queue: buffer,
                            disentangled: entry.entangled_with.is_none(),
                        },
                    );

                    // If the port was in transfer, and a global is requesting completion,
                    // we note the start of the completion.
                    MessagePortInfo {
                        state: TransferState::CompletionInProgress(router_id),
                        entangled_with: entry.entangled_with,
                    }
                },
                TransferState::CompletionFailed(buffer) |
                TransferState::CompletionRequested(_, buffer) => {
                    // If the completion had already failed,
                    // this is a request coming from a global to complete a new transfer,
                    // but we're still awaiting the return of the buffer
                    // from the first global who failed.
                    //
                    // So we note the request from the new global,
                    // and continue to buffer incoming messages
                    // and wait for the buffer used in the previous transfer to be returned.
                    //
                    // If another global requests completion in the CompletionRequested state,
                    // we simply swap the target router-id for the new one,
                    // keeping the buffer.
                    MessagePortInfo {
                        state: TransferState::CompletionRequested(router_id, buffer),
                        entangled_with: entry.entangled_with,
                    }
                },
                _ => {
                    warn!("Unexpected complete port transfer message received");
                    continue;
                },
            };
            self.message_ports.insert(port_id, new_info);
        }

        if !response.is_empty() {
            // Forward the buffered message-queue.
            if let Some(ipc_sender) = self.message_port_routers.get(&router_id) {
                if ipc_sender
                    .send(MessagePortMsg::CompleteTransfer(response))
                    .is_err()
                {
                    warn!("Constellation failed to send complete port transfer response.");
                }
            } else {
                warn!("No message-port sender for {:?}", router_id);
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_reroute_messageport(&mut self, port_id: MessagePortId, task: PortMessageTask) {
        let Some(info) = self.message_ports.get_mut(&port_id) else {
            return warn!(
                "Constellation asked to re-route msg to unknown messageport {:?}",
                port_id
            );
        };
        match &mut info.state {
            TransferState::Managed(router_id) | TransferState::CompletionInProgress(router_id) => {
                // In both the managed and completion of a transfer case, we forward the message.
                // Note that in both cases, if the port is transferred before the message is handled,
                // it will be sent back here and buffered while the transfer is ongoing.
                if let Some(ipc_sender) = self.message_port_routers.get(router_id) {
                    self.port_holders
                        .give_all([&task], self.message_port_router_owners.get(router_id));
                    let _ = ipc_sender.send(MessagePortMsg::NewTask(port_id, task));
                } else {
                    warn!("No message-port sender for {:?}", router_id);
                }
            },
            TransferState::TransferInProgress(queue) => queue.push_back(task),
            TransferState::CompletionFailed(queue) => queue.push_back(task),
            TransferState::CompletionRequested(_, queue) => queue.push_back(task),
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_messageport_shipped(&mut self, port_id: MessagePortId) {
        if let Some(info) = self.message_ports.get_mut(&port_id) {
            match info.state {
                TransferState::Managed(_) => {
                    // If shipped while managed, note the start of a transfer.
                    info.state = TransferState::TransferInProgress(VecDeque::new());
                },
                TransferState::CompletionInProgress(_) => {
                    // If shipped while completion of a transfer was in progress,
                    // the completion failed.
                    // This will be followed by a MessagePortTransferFailed message,
                    // containing the buffer we previously sent.
                    info.state = TransferState::CompletionFailed(VecDeque::new());
                },
                _ => warn!("Unexpected messageport shipped received"),
            }
        } else {
            warn!(
                "Constellation asked to mark unknown messageport as shipped {:?}",
                port_id
            );
        }
    }

    fn handle_new_messageport_router(
        &mut self,
        router_id: MessagePortRouterId,
        message_port_callbacks: GenericCallback<MessagePortMsg>,
    ) {
        self.message_port_routers
            .insert(router_id, message_port_callbacks);
    }

    fn handle_remove_messageport_router(&mut self, router_id: MessagePortRouterId) {
        self.message_port_routers.remove(&router_id);
    }

    fn handle_new_messageport(&mut self, router_id: MessagePortRouterId, port_id: MessagePortId) {
        match self.message_ports.entry(port_id) {
            // If it's a new port, we should not know about it.
            Entry::Occupied(_) => warn!(
                "Constellation asked to start tracking an existing messageport {:?}",
                port_id
            ),
            Entry::Vacant(entry) => {
                let info = MessagePortInfo {
                    state: TransferState::Managed(router_id),
                    entangled_with: None,
                };
                entry.insert(info);
            },
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_entangle_messageports(&mut self, port1: MessagePortId, port2: MessagePortId) {
        if let Some(info) = self.message_ports.get_mut(&port1) {
            info.entangled_with = Some(port2);
        } else {
            warn!(
                "Constellation asked to entangle unknown messageport: {:?}",
                port1
            );
        }
        if let Some(info) = self.message_ports.get_mut(&port2) {
            info.entangled_with = Some(port1);
        } else {
            warn!(
                "Constellation asked to entangle unknown messageport: {:?}",
                port2
            );
        }
    }

    #[servo_tracing::instrument(skip_all)]
    /// <https://html.spec.whatwg.org/multipage/#disentangle>
    fn handle_disentangle_messageports(
        &mut self,
        port1: MessagePortId,
        port2: Option<MessagePortId>,
    ) {
        // Disentangle initiatorPort and otherPort,
        // so that they are no longer entangled or associated with each other.
        // Note: If `port2` is some, then this is the first message
        // and `port1` is the initiatorPort, `port2` is the otherPort.
        // We can immediately remove the initiator.
        let _ = self.message_ports.remove(&port1);
        self.port_holders.forget(&port1);

        // Note: the none case is when otherPort sent this message
        // in response to completing its own local disentanglement.
        let Some(port2) = port2 else {
            return;
        };

        // Start disentanglement of the other port.
        if let Some(info) = self.message_ports.get_mut(&port2) {
            info.entangled_with = None;
            match &mut info.state {
                TransferState::Managed(router_id) |
                TransferState::CompletionInProgress(router_id) => {
                    // We try to disentangle the other port now,
                    // and if it has been transfered out by the time the message is received,
                    // it will be ignored,
                    // and disentanglement will be completed as part of the transfer.
                    if let Some(ipc_sender) = self.message_port_routers.get(router_id) {
                        let _ = ipc_sender.send(MessagePortMsg::CompleteDisentanglement(port2));
                    } else {
                        warn!("No message-port sender for {:?}", router_id);
                    }
                },
                _ => {
                    // Note: the port is in transfer, disentanglement will complete along with it.
                },
            }
        } else {
            warn!(
                "Constellation asked to disentangle unknown messageport: {:?}",
                port2
            );
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_broadcast_storage_event(
        &self,
        pipeline_id: PipelineId,
        storage: WebStorageType,
        url: ServoUrl,
        key: Option<String>,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        let origin = url.origin();
        let Some(source_pipeline) = self.pipelines.get(&pipeline_id) else {
            warn!("Received storage event broadcast request from closed pipeline.");
            return;
        };

        if source_pipeline.url.origin() != origin {
            return warn!(
                "Attempt to broadcast storage event from an origin not matching the source pipeline origin."
            );
        }
        // Added for Sanderling: nobody has opened the page yet, and its changes are its own.
        if self
            .webviews
            .get(&source_pipeline.webview_id)
            .is_some_and(|webview| webview.is_prepared)
        {
            return;
        }

        let interested = match self
            .pipeline_interests
            .get(&ConstellationInterest::StorageEvent)
        {
            Some(set) => set,
            None => return,
        }
        .iter()
        .filter_map(|interested_id| self.pipelines.get(interested_id));

        for pipeline in interested {
            if pipeline.id == pipeline_id || pipeline.url.origin() != origin {
                continue;
            }

            // https://html.spec.whatwg.org/multipage/#concept-storage-broadcast
            // "Step 3. Let remoteStorages be all Storage objects excluding storage whose:
            // type is storage's type
            // relevant settings object's origin is same origin with storage's relevant settings object's origin
            // and, if type is "session", whose relevant settings object's associated Document's
            // node navigable's traversable navigable is thisDocument's node navigable's
            // traversable navigable."
            if storage == WebStorageType::Session &&
                pipeline.webview_id != source_pipeline.webview_id
            {
                continue;
            }

            let msg = ScriptThreadMessage::DispatchStorageEvent(
                pipeline.id,
                storage,
                url.clone(),
                key.clone(),
                old_value.clone(),
                new_value.clone(),
            );
            if let Err(err) = pipeline.event_loop.send(msg) {
                warn!(
                    "{}: Failed to broadcast storage event to pipeline ({:?}).",
                    pipeline.id, err
                );
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_exit(&mut self) {
        debug!("Handling exit.");

        // TODO: add a timer, which forces shutdown if threads aren't responsive.
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.spare_event_loop = None;
        debugging::stop_all();

        self.mem_profiler_chan.send(mem::ProfilerMsg::Exit);

        // Tell all BHMs to exit, and to ensure their monitored components exit even when currently
        // hanging (on JS or sync XHR). This must be done before starting the process of closing all
        // pipelines.
        self.send_message_to_all_background_hang_monitors(BackgroundHangMonitorControlMsg::Exit);

        // Close the top-level browsing contexts
        let browsing_context_ids: Vec<_> = self
            .browsing_contexts
            .values()
            .filter(|browsing_context| browsing_context.is_top_level())
            .map(|browsing_context| (browsing_context.webview_id, browsing_context.id))
            .collect();
        for (webview_id, browsing_context_id) in browsing_context_ids {
            debug!(
                "{}: Removing top-level browsing context",
                browsing_context_id
            );
            self.close_browsing_context(webview_id, browsing_context_id);
        }

        // Close any pending changes and pipelines
        let pending_changes: Vec<_> = self
            .webviews
            .values_mut()
            .flat_map(|webview| webview.pending_changes.drain(..))
            .collect();
        for pending in pending_changes {
            debug!(
                "{}: Removing pending browsing context",
                pending.browsing_context_id
            );
            self.close_browsing_context(pending.webview_id, pending.browsing_context_id);
            debug!("{}: Removing pending pipeline", pending.new_pipeline_id);
            self.close_pipeline(pending.new_pipeline_id, DiscardBrowsingContext::Yes);
        }

        // In case there are browsing contexts which weren't attached, we close them.
        let browsing_context_ids: Vec<_> = self
            .browsing_contexts
            .iter()
            .map(|(browsing_context_id, browsing_context)| {
                (*browsing_context_id, browsing_context.webview_id)
            })
            .collect();

        for (browsing_context_id, webview_id) in browsing_context_ids {
            debug!(
                "{}: Removing detached browsing context",
                browsing_context_id
            );
            self.close_browsing_context(webview_id, browsing_context_id);
        }

        // In case there are pipelines which weren't attached to the pipeline tree, we close them.
        let pipeline_ids: Vec<PipelineId> = self.pipelines.keys().cloned().collect();
        for pipeline_id in pipeline_ids {
            debug!("{}: Removing detached pipeline", pipeline_id);
            self.close_pipeline(pipeline_id, DiscardBrowsingContext::Yes);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_shutdown(&mut self) {
        debug!("Handling shutdown.");

        for join_handle in self.event_loop_join_handles.drain(..) {
            if join_handle.join().is_err() {
                error!("Failed to join on a script-thread.");
            }
        }

        // In single process mode, join on the background hang monitor worker thread.
        drop(self.background_monitor_register.take());
        if let Some(join_handle) = self.background_monitor_register_join_handle.take() &&
            join_handle.join().is_err()
        {
            error!("Failed to join on the bhm background thread.");
        }

        // At this point, there are no active pipelines,
        // so we can safely block on other threads, without worrying about deadlock.
        // Channels to receive signals when threads are done exiting.
        let (core_ipc_sender, core_ipc_receiver) =
            generic_channel::oneshot().expect("Failed to create IPC channel!");
        let (public_client_storage_generic_sender, public_client_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (private_client_storage_generic_sender, private_client_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (private_cache_storage_generic_sender, private_cache_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (public_cache_storage_generic_sender, public_cache_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (public_indexeddb_ipc_sender, public_indexeddb_ipc_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (private_indexeddb_ipc_sender, private_indexeddb_ipc_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (public_web_storage_generic_sender, public_web_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");
        let (private_web_storage_generic_sender, private_web_storage_generic_receiver) =
            generic_channel::channel().expect("Failed to create generic channel!");

        debug!("Exiting core resource threads.");
        if let Err(e) = self
            .public_resource_threads
            .send(net_traits::CoreResourceMsg::Exit(core_ipc_sender))
        {
            warn!("Exit resource thread failed ({})", e);
        }

        #[cfg(feature = "devtools")]
        if let Some(ref chan) = self.devtools_sender {
            debug!("Exiting devtools.");
            let msg = DevtoolsControlMsg::FromChrome(ChromeToDevtoolsControlMsg::ServerExitMsg);
            if let Err(e) = chan.send(msg) {
                warn!("Exit devtools failed ({:?})", e);
            }
        }

        debug!("Exiting public client storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.public_storage_threads,
            ClientStorageThreadMessage::Exit(public_client_storage_generic_sender),
        ) {
            warn!("Exit public client storage thread failed ({})", e);
        }
        debug!("Exiting private client storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.private_storage_threads,
            ClientStorageThreadMessage::Exit(private_client_storage_generic_sender),
        ) {
            warn!("Exit private client storage thread failed ({})", e);
        }

        debug!("Exiting public cache storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.public_storage_threads,
            CacheStorageThreadMessage::Exit(public_cache_storage_generic_sender),
        ) {
            warn!("Exit public cache storage thread failed ({})", e);
        }
        debug!("Exiting private cache storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.private_storage_threads,
            CacheStorageThreadMessage::Exit(private_cache_storage_generic_sender),
        ) {
            warn!("Exit private cache storage thread failed ({})", e);
        }

        debug!("Exiting public indexeddb resource threads.");
        if let Err(e) =
            self.public_storage_threads
                .send(IndexedDBThreadMsg::Sync(SyncOperation::Exit(
                    public_indexeddb_ipc_sender,
                )))
        {
            warn!("Exit public indexeddb thread failed ({})", e);
        }

        debug!("Exiting private indexeddb resource threads.");
        if let Err(e) =
            self.private_storage_threads
                .send(IndexedDBThreadMsg::Sync(SyncOperation::Exit(
                    private_indexeddb_ipc_sender,
                )))
        {
            warn!("Exit private indexeddb thread failed ({})", e);
        }

        debug!("Exiting public web storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.public_storage_threads,
            WebStorageThreadMsg::Exit(public_web_storage_generic_sender),
        ) {
            warn!("Exit public web storage thread failed ({})", e);
        }

        debug!("Exiting private web storage thread.");
        if let Err(e) = generic_channel::GenericSend::send(
            &self.private_storage_threads,
            WebStorageThreadMsg::Exit(private_web_storage_generic_sender),
        ) {
            warn!("Exit private web storage thread failed ({})", e);
        }

        #[cfg(feature = "bluetooth")]
        {
            debug!("Exiting bluetooth thread.");
            if let Err(e) = self.bluetooth_ipc_sender.send(BluetoothRequest::Exit) {
                warn!("Exit bluetooth thread failed ({})", e);
            }
        }

        self.service_workers.exit();

        let canvas_exit_receiver = if let Some(canvas_sender) = self.canvas.get() {
            debug!("Exiting Canvas Paint thread.");
            let (canvas_exit_sender, canvas_exit_receiver) = unbounded();
            if let Err(e) = canvas_sender.send(ConstellationCanvasMsg::Exit(canvas_exit_sender)) {
                warn!("Exit Canvas Paint thread failed ({})", e);
            }
            Some(canvas_exit_receiver)
        } else {
            None
        };

        debug!("Exiting GLPlayer thread.");
        WindowGLContext::get().exit();

        // Wait for the canvas thread to exit before shutting down the font service, as
        // canvas might still be using the system font service before shutting down.
        if let Some(canvas_exit_receiver) = canvas_exit_receiver {
            let _ = canvas_exit_receiver.recv();
        }

        debug!("Exiting the system font service thread.");
        self.system_font_service.exit();

        // Receive exit signals from threads.
        if let Err(e) = core_ipc_receiver.recv() {
            warn!("Exit resource thread failed ({:?})", e);
        }
        if let Err(e) = public_client_storage_generic_receiver.recv() {
            warn!("Exit public client storage thread failed ({:?})", e);
        }
        if let Err(e) = private_client_storage_generic_receiver.recv() {
            warn!("Exit private client storage thread failed ({:?})", e);
        }
        if let Err(e) = private_cache_storage_generic_receiver.recv() {
            warn!("Exit private cache storage thread failed ({:?})", e);
        }
        if let Err(e) = public_cache_storage_generic_receiver.recv() {
            warn!("Exit public cache storage thread failed ({:?})", e);
        }
        if let Err(e) = public_indexeddb_ipc_receiver.recv() {
            warn!("Exit public indexeddb thread failed ({:?})", e);
        }
        if let Err(e) = private_indexeddb_ipc_receiver.recv() {
            warn!("Exit private indexeddb thread failed ({:?})", e);
        }
        if let Err(e) = public_web_storage_generic_receiver.recv() {
            warn!("Exit public web storage thread failed ({:?})", e);
        }
        if let Err(e) = private_web_storage_generic_receiver.recv() {
            warn!("Exit private web storage thread failed ({:?})", e);
        }

        debug!("Shutting-down IPC router thread in constellation.");
        ROUTER.shutdown();

        debug!("Shutting-down the async runtime in constellation.");
        self.async_runtime.shutdown();
    }

    fn tell_caches_client_gone(&self, client: PipelineId) {
        for threads in [&self.public_storage_threads, &self.private_storage_threads] {
            let message = CacheStorageThreadMessage::ClientGone(client);
            if let Err(error) = GenericSend::send(threads, message) {
                warn!("Could not tell the caches that a page has gone: {error}");
            }
        }
    }

    /// Added for Sanderling: they need the rest of the constellation too.
    fn with_service_workers(&mut self, act: impl FnOnce(&mut ServiceWorkers, &mut Self)) {
        let mut workers = std::mem::take(&mut self.service_workers);
        act(&mut workers, self);
        self.service_workers = workers;
    }

    /// Added for Sanderling: the processes that this one has started, and whose they are.
    fn list_processes(&self) -> Vec<ProcessUse> {
        let mut uses: FxHashMap<ScriptEventLoopId, (ProcessOwner, Vec<_>)> = FxHashMap::default();
        for pipeline in self.pipelines.values() {
            let event_loop = &pipeline.event_loop;
            let (_, pages) = (uses.entry(event_loop.id()))
                .or_insert_with(|| (event_loop.owner(), Vec::new()));
            pages.push((pipeline.webview_id, self.role_of(pipeline)));
        }
        let helpers = crate::sandboxing::helpers();
        (self.process_manager.numbers().chain(helpers))
            .map(|(id, event_loop)| {
                let found = event_loop.and_then(|event_loop| uses.get(&event_loop)).cloned();
                let (owner, pages) = found.unwrap_or((ProcessOwner::Browser, Vec::new()));
                ProcessUse { id, owner, pages }
            })
            .collect()
    }

    /// Added for Sanderling.
    fn role_of(&self, pipeline: &Pipeline) -> PageRole {
        let is_top = pipeline.browsing_context_id == pipeline.webview_id;
        // The frames of a page that was left are still those of the page.
        let around = |page: &&Pipeline| {
            let context = self.browsing_contexts.get(&page.browsing_context_id)?;
            self.pipelines.get(&context.parent_pipeline_id?)
        };
        let mut pages = std::iter::successors(Some(pipeline), around);
        if is_top && pipeline.load_data.url.as_str() == SLEEPING_PAGE {
            PageRole::Asleep
        } else if pages.any(|page| page.left_at.is_some()) {
            PageRole::Left
        } else if is_top {
            PageRole::Top
        } else {
            PageRole::Frame
        }
    }

    /// Added for Sanderling: what service workers have to know of a page.
    fn page_of(&self, pipeline: &Pipeline) -> Page {
        let place = pipeline.frame_place();
        let origin = pipeline.load_data.page_origin();
        // The address can be another one of the same site by now, after a redirect.
        let origin = match pipeline.url.origin() {
            now if origin.is_tuple() && now.is_tuple() => now,
            _ => origin,
        };
        let context = self.browsing_contexts.get(&pipeline.browsing_context_id);
        let is_private = context.is_some_and(|context| context.is_private);
        let webview = self.webviews.get(&pipeline.webview_id);
        let is_top = pipeline.browsing_context_id == pipeline.webview_id;
        Page {
            id: pipeline.id,
            frame: pipeline.browsing_context_id,
            partition: StorageKey::new(&origin, &place)
                .filter(|_| !service_workers::is_barred(pipeline.id))
                .map(|key| (key, is_private)),
            place,
            url: pipeline.url.clone(),
            frame_type: match (is_top, pipeline.opener) {
                (false, _) => ServiceWorkerFrameType::Nested,
                (true, Some(_)) => ServiceWorkerFrameType::Auxiliary,
                (true, None) => ServiceWorkerFrameType::TopLevel,
            },
            is_visible: pipeline.left_at.is_none() && webview.is_some_and(|webview| !webview.hidden()),
            is_focused: webview.is_some_and(|webview| {
                webview.is_in_front() &&
                    webview.focused_browsing_context_id == pipeline.browsing_context_id
            }),
            is_left: pipeline.left_at.is_some(),
            event_loop: pipeline.event_loop.clone(),
        }
    }

    /// Added for Sanderling: the screen stays on as long as one page wants it.
    fn keep_screen_on(&mut self, page: PipelineId, is_kept: bool) {
        let pages = &mut self.pages_that_keep_screen_on;
        let was_kept = !pages.is_empty();
        if is_kept && self.pipelines.contains_key(&page) {
            pages.insert(page);
        } else {
            pages.remove(&page);
        }
        let result = match (was_kept, !pages.is_empty()) {
            (false, true) => self.wake_lock_provider.acquire(WakeLockType::Screen),
            (true, false) => self.wake_lock_provider.release(WakeLockType::Screen),
            _ => return,
        };
        if let Err(error) = result {
            warn!("The screen does not listen: {error}");
        }
    }

    fn handle_pipeline_exited(&mut self, pipeline_id: PipelineId, exit_source: PipelineExitSource) {
        debug!("{}: Exited", pipeline_id);
        self.remove_worker_animation_frame_providers_for_pipeline(pipeline_id);
        self.web_locks.remove_page(pipeline_id);
        self.keep_screen_on(pipeline_id, false);
        #[cfg(feature = "webgl")]
        if let Some(webgl_threads) = &self.webgl_threads {
            webgl_threads.remove_contexts_of(pipeline_id);
        }

        let Some(pipeline) = self.pipelines.remove(&pipeline_id) else {
            return;
        };
        page_redirects::forget(pipeline_id);
        pipeline.event_loop.forget_page(pipeline_id);
        page_policies::forget(pipeline_id);
        opener_policy::forget(pipeline_id);
        self.pending_approval_navigations.remove(&pipeline_id);
        pipeline.event_loop.remove_page(pipeline_id);
        self.look_for_unneeded_processes_at = Some(Instant::now());
        let_go_all_of(pipeline_id);
        self.tell_caches_client_gone(pipeline_id);
        let page = self.page_of(&pipeline);
        self.with_service_workers(|workers, world| workers.page_has_gone(world, &page));

        // Let the embedding layer release resources it is holding on this pipeline's behalf.
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::PipelineExited(pipeline_id));

        // Clean up any registered interests for this pipeline.
        self.pipeline_interests.retain(|_, set| {
            set.remove(&pipeline_id);
            !set.is_empty()
        });

        // Now that the Script and Constellation parts of Servo no longer have a reference to
        // this pipeline, tell `Paint` that it has shut down. This is delayed until the
        // last moment.
        self.paint_proxy.send(PaintMessage::PipelineExited(
            pipeline.webview_id,
            pipeline.id,
            exit_source,
        ));
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_send_error(&mut self, pipeline_id: PipelineId, error: SendError) {
        error!("Error sending message to {pipeline_id:?}: {error}",);

        // Ignore errors from unknown Pipelines.
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return;
        };

        // Treat send error the same as receiving a panic message
        self.handle_panic_in_webview(
            pipeline.webview_id,
            &format!("Send failed ({error})"),
            &None,
        );
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_panic(
        &mut self,
        event_loop_id: Option<ScriptEventLoopId>,
        reason: String,
        backtrace: Option<String>,
    ) {
        if self.hard_fail {
            // It's quite difficult to make Servo exit cleanly if some threads have failed.
            // Hard fail exists for test runners so we crash and that's good enough.
            error!("Pipeline failed in hard-fail mode.  Crashing!");
            process::exit(1);
        }

        let Some(event_loop_id) = event_loop_id else {
            return;
        };
        debug!("Panic handler for {event_loop_id:?}: {reason:?}",);

        let mut webview_ids = HashSet::new();
        let mut crashed_pipelines = Vec::new();
        for pipeline in self.pipelines.values() {
            if pipeline.event_loop.id() == event_loop_id {
                crashed_pipelines.push(pipeline.id);
                webview_ids.insert(pipeline.webview_id);
            }
        }

        // Sanderling: that may have been the fault of machine code from an earlier process.
        if let Some(event_loop) = (self.pipelines.values())
            .map(|pipeline| &pipeline.event_loop)
            .find(|event_loop| event_loop.id() == event_loop_id)
        {
            event_loop.note_crash();
        }

        for webview_id in webview_ids {
            self.handle_panic_in_webview(webview_id, &reason, &backtrace);
        }

        for pipeline_id in crashed_pipelines {
            self.close_pipeline(pipeline_id, DiscardBrowsingContext::No);
            // The pipeline is now unreachable, so we should consider it gone. We should
            // not try to send any subsequent messages to this pipeline. all() here ensures
            // that `Paint` cleans up the pipeline display immediately without waiting for
            // confirmation from the event loop.
            self.handle_pipeline_exited(pipeline_id, PipelineExitSource::all());
        }
    }

    fn handle_panic_in_webview(
        &mut self,
        webview_id: WebViewId,
        reason: &String,
        backtrace: &Option<String>,
    ) {
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::Panic(
                webview_id,
                reason.clone(),
                backtrace.clone(),
            ));

        let browsing_context_id = BrowsingContextId::from(webview_id);
        let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) else {
            return warn!("failed browsing context is missing");
        };
        let viewport_details = browsing_context.viewport_details;
        let pipeline_id = browsing_context.pipeline_id;

        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return warn!("failed pipeline is missing");
        };
        let opener = pipeline.opener;

        let old_pipeline_id = pipeline_id;
        let Some(old_load_data) = self.refresh_load_data(pipeline_id) else {
            return warn!("failed pipeline is missing");
        };

        self.close_browsing_context_children(
            webview_id,
            browsing_context_id,
            DiscardBrowsingContext::No,
        );

        if old_load_data.crash.is_some() {
            return error!("crash page crashed");
        }

        warn!("creating replacement pipeline for crash page");

        let new_pipeline_id = PipelineId::new();
        let new_load_data = LoadData {
            crash: Some(
                backtrace
                    .clone()
                    .map(|backtrace| format!("{reason}\n{backtrace}"))
                    .unwrap_or_else(|| reason.clone()),
            ),
            creation_sandboxing_flag_set: SandboxingFlagSet::all(),
            ..old_load_data.clone()
        };

        let is_private = false;
        self.new_pipeline(
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            None,
            opener,
            viewport_details,
            new_load_data,
            is_private,
            TargetSnapshotParams::default(),
            None,
        );

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return warn!("Adding pending change to unknown WebView: {webview_id:?}");
        };
        webview.add_pending_change(SessionHistoryChange {
            webview_id,
            browsing_context_id,
            new_pipeline_id,
            // Pipeline already closed by close_browsing_context_children, so we can pass Yes here
            // to avoid closing again in handle_activate_document_msg (though it would be harmless)
            replace: Some(NeedsToReload::Yes(old_pipeline_id, old_load_data)),
            new_browsing_context_info: None,
            viewport_details,
        });
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_set_has_system_focus(&mut self, webview_id: WebViewId, has_system_focus: bool) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return warn!("Tried to focus a nonexistent WebView: {webview_id:?}");
        };
        if !webview.set_has_system_focus(has_system_focus) {
            return;
        }
        let state = webview.state();
        self.send_webview_state(state);
    }

    /// Added for Sanderling.
    fn handle_open_prepared(&mut self, webview_id: WebViewId) {
        if let Some(webview) = self.webviews.get_mut(&webview_id) &&
            std::mem::take(&mut webview.is_prepared)
        {
            let state = webview.state();
            self.tell_storage_of_prepared(webview_id, PreparedStorage::Open);
            self.send_webview_state(state);
        }
    }

    /// Added for Sanderling: does to the page what following a link would do to it.
    fn handle_set_webview_left(&mut self, webview_id: WebViewId, is_left: bool) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        if std::mem::replace(&mut webview.is_left, is_left) == is_left {
            return;
        }
        let Some(pipeline_id) = self
            .browsing_contexts
            .get(&BrowsingContextId::from(webview_id))
            .map(|context| context.pipeline_id)
        else {
            return;
        };
        if is_left && let Some(pipeline) = self.pipelines.get(&pipeline_id) {
            let _ = pipeline
                .event_loop
                .send(ScriptThreadMessage::UnloadDocument(pipeline_id));
        }
        self.update_activity(pipeline_id);
    }

    fn tell_storage_of_prepared(&self, webview_id: WebViewId, step: PreparedStorage) {
        let message = WebStorageThreadMsg::Prepared(webview_id, step);
        if let Err(error) = GenericSend::send(&self.public_storage_threads, message) {
            warn!("Could not tell the storage of a prepared page: {error}");
        }
    }

    fn send_webview_state(&self, state: WebViewState) {
        for event_loop in self.event_loops() {
            if let Err(error) =
                event_loop.send(ScriptThreadMessage::UpdateWebViewState(state.clone()))
            {
                warn!(
                    "Sending to closed event loop ({:?}): {error}",
                    event_loop.id()
                );
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_log_entry(
        &mut self,
        event_loop_id: Option<ScriptEventLoopId>,
        thread_name: Option<String>,
        entry: LogEntry,
    ) {
        if let LogEntry::Panic(ref reason, ref backtrace) = entry {
            self.handle_panic(event_loop_id, reason.clone(), Some(backtrace.clone()));
        }

        match entry {
            LogEntry::Panic(reason, _) | LogEntry::Error(reason) | LogEntry::Warn(reason) => {
                // VecDeque::truncate is unstable
                if WARNINGS_BUFFER_SIZE <= self.handled_warnings.len() {
                    self.handled_warnings.pop_front();
                }
                self.handled_warnings.push_back((thread_name, reason));
            },
        }
    }

    fn update_pressed_mouse_buttons(&mut self, event: &MouseButtonEvent) {
        let Ok(buttons) = MouseButtons::try_from(event.button) else {
            return;
        };
        match event.action {
            MouseButtonAction::Down => {
                self.pressed_mouse_buttons |= buttons;
            },
            MouseButtonAction::Up => {
                self.pressed_mouse_buttons &= !(buttons);
            },
        }
    }

    #[expect(deprecated)]
    fn update_active_keybord_modifiers(&mut self, event: &KeyboardEvent) {
        self.active_keyboard_modifiers = event.event.modifiers;

        // `KeyboardEvent::modifiers` contains the pre-existing modifiers before this key was
        // either pressed or released, but `active_keyboard_modifiers` should track the subsequent
        // state. If this event will update that state, we need to ensure that we are tracking what
        // the event changes.
        let Key::Named(named_key) = event.event.key else {
            return;
        };

        let modified_modifier = match named_key {
            NamedKey::Alt => Modifiers::ALT,
            NamedKey::AltGraph => Modifiers::ALT_GRAPH,
            NamedKey::CapsLock => Modifiers::CAPS_LOCK,
            NamedKey::Control => Modifiers::CONTROL,
            NamedKey::Fn => Modifiers::FN,
            NamedKey::FnLock => Modifiers::FN_LOCK,
            NamedKey::Meta => Modifiers::META,
            NamedKey::NumLock => Modifiers::NUM_LOCK,
            NamedKey::ScrollLock => Modifiers::SCROLL_LOCK,
            NamedKey::Shift => Modifiers::SHIFT,
            NamedKey::Symbol => Modifiers::SYMBOL,
            NamedKey::SymbolLock => Modifiers::SYMBOL_LOCK,
            NamedKey::Hyper => Modifiers::HYPER,
            // The web doesn't make a distinction between these keys (there is only
            // "meta") so map "super" to "meta".
            NamedKey::Super => Modifiers::META,
            _ => return,
        };
        match event.event.state {
            KeyState::Down => self.active_keyboard_modifiers.insert(modified_modifier),
            KeyState::Up => self.active_keyboard_modifiers.remove(modified_modifier),
        }
    }

    fn set_accessibility_active(&mut self, webview_id: WebViewId, active: bool) {
        if !(pref!(accessibility_enabled)) {
            return;
        }

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };

        webview.accessibility_active = active;
        let Some(pipeline_id) = webview.active_top_level_pipeline_id else {
            return;
        };
        let epoch = webview.active_top_level_pipeline_epoch;
        // Forward the activation to the webview’s active top-level pipeline, if any. For inactive
        // pipelines (documents in bfcache), we only need to forward the activation if and when they
        // become active (see set_frame_tree_for_webview()).
        // There are two sites like this; this is the a11y activation site.
        self.send_message_to_pipeline(
            pipeline_id,
            ScriptThreadMessage::SetAccessibilityActive(pipeline_id, active, epoch),
            "Set accessibility active after closure",
        );
        if let Some(frame_tree) = self.browsing_context_to_sendable(webview_id.into()) {
            self.update_accessible_frames(webview_id, pipelines_in_frames(&frame_tree));
        }
    }

    /// Sanderling: pages in frames describe themselves as well, with an epoch of nought, which no
    /// page of a whole tab has.
    fn update_accessible_frames(&mut self, webview_id: WebViewId, frames: HashSet<PipelineId>) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        let frames = match webview.accessibility_active {
            true => frames,
            false => HashSet::new(),
        };
        let before = std::mem::replace(&mut webview.accessible_frames, frames.clone());
        let changes = (before.difference(&frames).map(|frame| (*frame, false)))
            .chain(frames.difference(&before).map(|frame| (*frame, true)));
        for (frame, active) in changes {
            // Some have ended by now.
            if self.pipelines.contains_key(&frame) {
                self.send_message_to_pipeline(
                    frame,
                    ScriptThreadMessage::SetAccessibilityActive(frame, active, Epoch::default()),
                    "Set accessibility active after closure",
                );
            }
        }
    }

    fn forward_accessibility_action(&mut self, action_request: ActionRequest) {
        let Some(pipeline_id) = self
            .pipelines
            .keys()
            .copied()
            .find(|&pipeline_id| TreeId::from(pipeline_id) == action_request.target_tree)
        else {
            warn!(
                "Could not complete accessibility action {action_request:?}: no matching pipeline."
            );
            return;
        };

        self.send_message_to_pipeline(
            pipeline_id,
            ScriptThreadMessage::ForwardAccessibilityAction(pipeline_id, action_request),
            "Action request failed: sending message to pipeline failed.",
        );
    }

    fn handle_clear_session_history(&mut self, webview_id: WebViewId) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        webview.session_history.future.clear();
        webview.session_history.past.clear();
        self.notify_history_changed(webview_id);
    }

    fn forward_input_event(
        &mut self,
        webview_id: WebViewId,
        event: InputEventAndId,
        hit_test_result: Option<PaintHitTestResult>,
    ) {
        let is_use = matches!(
            event.event,
            InputEvent::MouseButton(_) | InputEvent::Keyboard(_) | InputEvent::EditingAction(_)
        ) || matches!(&event.event, InputEvent::Touch(touch)
            if matches!(touch.event_type, TouchEventType::Down | TouchEventType::Up));
        if is_use {
            gateway::note_input(webview_id);
        }

        if let InputEvent::MouseButton(event) = &event.event {
            self.update_pressed_mouse_buttons(event);
        }

        if let InputEvent::Keyboard(event) = &event.event {
            self.update_active_keybord_modifiers(event);
        }

        // The constellation tracks the state of pressed mouse buttons and keyboard
        // modifiers and updates the event here to reflect the current state.
        let pressed_mouse_buttons = self.pressed_mouse_buttons;
        let active_keyboard_modifiers = self.active_keyboard_modifiers;

        let event_id = event.id;
        // Sanderling: what is under the mouse can come from the process that draws, which could be
        // taken over. It must not send clicks to another tab, or count them as use of its page.
        let is_of_other_tab = hit_test_result
            .as_ref()
            .and_then(|hit| self.pipelines.get(&hit.pipeline_id))
            .is_some_and(|pipeline| pipeline.webview_id != webview_id);
        let webview = self.webviews.get_mut(&webview_id).filter(|_| !is_of_other_tab);
        let Some(webview) = webview else {
            warn!("Got input event for unknown WebViewId, or a page of another: {webview_id:?}");
            self.constellation_to_embedder_proxy.send(
                ConstellationToEmbedderMsg::InputEventsHandled(
                    webview_id,
                    vec![InputEventOutcome {
                        id: event_id,
                        result: Default::default(),
                    }],
                ),
            );
            return;
        };

        let event = ConstellationInputEvent {
            hit_test_result,
            pressed_mouse_buttons,
            active_keyboard_modifiers,
            event,
        };

        // Sanderling: the page and those around it have been used now, see `may_navigate`.
        let mut used = is_use
            .then(|| webview.target_pipeline_id_for_input_event(&event, &self.browsing_contexts))
            .flatten();
        while let Some(pipeline) = used.and_then(|page| self.pipelines.get_mut(&page)) {
            pipeline.was_used = true;
            used = (self.browsing_contexts.get(&pipeline.browsing_context_id))
                .and_then(|context| context.parent_pipeline_id);
        }

        if !webview.forward_input_event(event, &self.pipelines, &self.browsing_contexts) {
            self.constellation_to_embedder_proxy.send(
                ConstellationToEmbedderMsg::InputEventsHandled(
                    webview_id,
                    vec![InputEventOutcome {
                        id: event_id,
                        result: Default::default(),
                    }],
                ),
            );
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_new_top_level_browsing_context(
        &mut self,
        url: ServoUrl,
        opener: Option<ImmutableOrigin>,
        NewWebViewDetails {
            webview_id,
            viewport_details,
            user_content_manager_id,
            prepared_from,
        }: NewWebViewDetails,
    ) {
        let pipeline_id = PipelineId::new();
        let browsing_context_id = BrowsingContextId::from(webview_id);
        let mut load_data = LoadData::new_for_new_unrelated_webview(url);
        // Added for Sanderling.
        if let Some((from, url)) = &prepared_from {
            load_data.referrer = Referrer::ReferrerUrl(url.clone());
            let step = PreparedStorage::Begin { from: *from };
            self.tell_storage_of_prepared(webview_id, step);
        }
        if let Some(opener) = opener {
            load_data.load_origin = LoadOrigin::Script(MutableOrigin::new(opener).snapshot());
        }
        let is_private = false;

        // Register this new top-level browsing context id as a webview and set
        // its focused browsing context to be itself.
        let mut new_webview = ConstellationWebView::new(
            webview_id,
            // https://html.spec.whatwg.org/multipage/#creating-a-new-browsing-context-group
            Rc::new(RefCell::new(BrowsingContextGroup::default())),
            browsing_context_id,
            user_content_manager_id,
        );
        new_webview.is_prepared = prepared_from.is_some();
        new_webview.add_pending_change(SessionHistoryChange {
            webview_id,
            browsing_context_id,
            new_pipeline_id: pipeline_id,
            replace: None,
            new_browsing_context_info: Some(NewBrowsingContextInfo {
                parent_pipeline_id: None,
                is_private,
                inherited_secure_context: None,
                upgrade_insecure_navigations_set: HashSet::new(),
            }),
            viewport_details,
        });
        self.webviews.insert(webview_id, new_webview);

        self.new_pipeline(
            pipeline_id,
            browsing_context_id,
            webview_id,
            None,
            None,
            viewport_details,
            load_data,
            is_private,
            TargetSnapshotParams::default(),
            None,
        );

        self.system_font_service
            .prefetch_font_keys_for_painter(PainterId::from(webview_id));
    }

    #[servo_tracing::instrument(skip_all)]
    /// <https://html.spec.whatwg.org/multipage/#destroy-a-top-level-traversable>
    fn handle_close_top_level_browsing_context(&mut self, webview_id: WebViewId) {
        debug!("{webview_id}: Closing");

        // Added for Sanderling.
        if self
            .webviews
            .get(&webview_id)
            .is_some_and(|webview| webview.is_prepared)
        {
            self.tell_storage_of_prepared(webview_id, PreparedStorage::GiveUp);
        }

        // The tab is gone: drop its last-input time so it cannot authorize a clipboard read.
        gateway::forget_input(webview_id);
        sanderling_media::capture::end(webview_id);

        self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStop);
        self.webdriver_load_status_senders.remove(&webview_id);

        // Step 1. Let browsingContext be traversable's active browsing context.
        let browsing_context_id = BrowsingContextId::from(webview_id);
        // Step 2. For each historyEntry in traversable's session history
        // Step 2.1 Let document be historyEntry's document.
        // Step 2.2 If document is not null, then destroy a document and its
        // descendants given document.

        // Step 3. Remove browsingContext.
        self.close_browsing_context(webview_id, browsing_context_id);

        // Step 4. Remove traversable from the user interface (e.g., close or
        // hide its tab in a tabbed browser).
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::WebViewClosed(webview_id));

        // Step 5. Remove traversable from the user agent's top-level traversable set.
        if let Some(mut webview) = self.webviews.remove(&webview_id) {
            // Any queued history traversal requests are never going to finish at this point,
            // so notify the embedder that they are now finished.
            if let Some(ongoing_request) = webview.ongoing_history_traversal_request {
                self.notify_embedder_of_completed_session_history_traversal_request(
                    &ongoing_request.traversal_request,
                );
            }
            for request in webview.session_history_traversal_request_queue.drain(..) {
                self.notify_embedder_of_completed_session_history_traversal_request(&request);
            }
        }

        debug!("{webview_id}: Closed");
    }

    /// Added for Sanderling: `close()` for a window of another site. Sign-in windows are often
    /// closed by the page that has opened them.
    fn handle_close_window(
        &mut self,
        opener_webview_id: WebViewId,
        browsing_context_id: BrowsingContextId,
    ) {
        let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) else {
            return;
        };
        let webview_id = browsing_context.webview_id;
        let is_from_opener = self
            .pipelines
            .get(&browsing_context.pipeline_id)
            .and_then(|pipeline| self.browsing_contexts.get(&pipeline.opener?))
            .is_some_and(|opener| opener.webview_id == opener_webview_id);
        if is_from_opener && browsing_context_id == webview_id {
            self.handle_close_top_level_browsing_context(webview_id);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_iframe_size_msg(&mut self, webview_id: WebViewId, iframe_sizes: Vec<IFrameSizeMsg>) {
        for IFrameSizeMsg {
            browsing_context_id,
            size,
            type_,
        } in iframe_sizes
        {
            self.resize_browsing_context(webview_id, size, type_, browsing_context_id);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_finish_javascript_evaluation(
        &mut self,
        evaluation_id: JavaScriptEvaluationId,
        result: Result<JSValue, JavaScriptEvaluationError>,
    ) {
        self.scripts_of_browser.remove(&evaluation_id);
        self.constellation_to_embedder_proxy.send(
            ConstellationToEmbedderMsg::FinishJavaScriptEvaluation(evaluation_id, result),
        );
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_subframe_load_finished(
        &mut self,
        pipeline_id: PipelineId,
        aborted: bool,
        initial_about_blank: bool,
    ) {
        let browsing_context_id = match self.pipelines.get(&pipeline_id) {
            Some(pipeline) => pipeline.browsing_context_id,
            None => return warn!("Subframe ({pipeline_id:?}) load finished after closure"),
        };
        let parent_pipeline_id = match self.browsing_contexts.get(&browsing_context_id) {
            Some(browsing_context) => browsing_context.parent_pipeline_id,
            None => {
                return warn!(
                    "Subframe ({pipeline_id:?}) load finished in closed {browsing_context_id:?}",
                );
            },
        };
        let Some(parent_pipeline_id) = parent_pipeline_id else {
            return warn!("Subframe ({pipeline_id:?}) has no parent");
        };

        let msg = ScriptThreadMessage::IFrameLoadFinished {
            target: browsing_context_id,
            parent: parent_pipeline_id,
            child: pipeline_id,
            aborted,
            initial_about_blank,
        };

        let result = match self.pipelines.get(&parent_pipeline_id) {
            Some(parent) => parent.event_loop.send(msg),
            None => {
                return warn!(
                    "Parent pipeline ({parent_pipeline_id:?}) browsing context loaded after closure",
                );
            },
        };

        if let Err(e) = result {
            self.handle_send_error(parent_pipeline_id, e);
        }
    }

    /// The script thread associated with pipeline_id has loaded a URL in an
    /// iframe via script. This will result in a new pipeline being spawned and
    /// a child being added to the parent browsing context. This message is never
    /// the result of a page navigation.
    #[servo_tracing::instrument(skip_all)]
    fn handle_script_loaded_url_in_iframe_msg(&mut self, load_info: IFrameLoadInfoWithData) {
        let IFrameLoadInfo {
            parent_pipeline_id,
            browsing_context_id,
            webview_id,
            new_pipeline_id,
            is_private,
            mut history_handling,
            target_snapshot_params,
            name,
            ..
        } = load_info.info;

        // If no url is specified, reload.
        let old_pipeline = load_info
            .old_pipeline_id
            .and_then(|id| self.pipelines.get(&id));

        // Replacement enabled also takes into account whether the document is "completely loaded",
        // see https://html.spec.whatwg.org/multipage/#the-iframe-element:completely-loaded
        if let Some(old_pipeline) = old_pipeline {
            if !old_pipeline.completely_loaded {
                history_handling = NavigationHistoryBehavior::Replace;
            }
            debug!(
                "{:?}: Old pipeline is {}completely loaded",
                load_info.old_pipeline_id,
                if old_pipeline.completely_loaded {
                    ""
                } else {
                    "not "
                }
            );
        }

        let is_parent_private = {
            let parent_browsing_context_id = match self.pipelines.get(&parent_pipeline_id) {
                Some(pipeline) => pipeline.browsing_context_id,
                None => {
                    return warn!(
                        "{parent_pipeline_id}: Script loaded url in iframe \
                        {browsing_context_id} in closed parent pipeline",
                    );
                },
            };

            let Some(ctx) = self.browsing_contexts.get(&parent_browsing_context_id) else {
                return warn!(
                    "{parent_browsing_context_id}: Script loaded url in \
                     iframe {browsing_context_id} in closed parent browsing context",
                );
            };
            ctx.is_private
        };
        let is_private = is_private || is_parent_private;

        let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) else {
            return warn!(
                "{browsing_context_id}: Script loaded url in iframe with closed browsing context",
            );
        };

        let replace = if history_handling == NavigationHistoryBehavior::Replace {
            Some(NeedsToReload::No(browsing_context.pipeline_id))
        } else {
            None
        };

        let browsing_context_size = browsing_context.viewport_details;
        debug_assert_eq!(browsing_context_size, load_info.viewport_details);

        // Create the new pipeline, attached to the parent and push to pending changes
        self.new_pipeline(
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            Some(parent_pipeline_id),
            None,
            browsing_context_size,
            load_info.load_data,
            is_private,
            target_snapshot_params,
            name,
        );

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            warn!("Could not find WebView for script-loaded iframe: ({webview_id:?})");
            return;
        };

        // This is a transitional implementation of
        // <https://html.spec.whatwg.org/multipage/#set-the-ongoing-navigation>
        // where setting the ongoing navigation should cancel any previously ongoing
        // navigation.
        let superseded_pending_changes =
            webview.remove_pending_changes_for_browsing_context_id(browsing_context_id);
        webview.add_pending_change(SessionHistoryChange {
            webview_id,
            browsing_context_id,
            new_pipeline_id,
            replace,
            // Browsing context for iframe already exists.
            new_browsing_context_info: None,
            viewport_details: load_info.viewport_details,
        });
        for change in superseded_pending_changes {
            self.close_pipeline(change.new_pipeline_id, DiscardBrowsingContext::No);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_script_new_iframe(&mut self, mut load_info: IFrameLoadInfoWithData) {
        let IFrameLoadInfo {
            parent_pipeline_id,
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            is_private,
            ..
        } = load_info.info;

        let (script_sender, group, parent_browsing_context_id) =
            match self.pipelines.get(&parent_pipeline_id) {
                Some(pipeline) => (
                    pipeline.event_loop.clone(),
                    pipeline.group.clone(),
                    pipeline.browsing_context_id,
                ),
                None => {
                    return warn!(
                        "{}: Script loaded url in closed iframe pipeline",
                        parent_pipeline_id
                    );
                },
            };
        let (is_parent_private, is_parent_secure, parent_upgrade_insecure_navigations_set) =
            match self.browsing_contexts.get(&parent_browsing_context_id) {
                Some(ctx) => (
                    ctx.is_private,
                    ctx.inherited_secure_context,
                    ctx.upgrade_insecure_navigations_set.clone(),
                ),
                None => {
                    return warn!(
                        "{}: New iframe {} loaded in closed parent browsing context",
                        parent_browsing_context_id, browsing_context_id,
                    );
                },
            };

        let webview_hidden = self
            .webviews
            .get(&webview_id)
            .is_none_or(|webview| webview.hidden());
        let is_private = is_private || is_parent_private;
        load_info.load_data.parent_place =
            self.pipelines.get(&parent_pipeline_id).map(Pipeline::frame_place);
        self.limit_frame_features(Some(parent_pipeline_id), &mut load_info.load_data);
        load_info.load_data.privacy_control =
            page_policies::settle_privacy_control(new_pipeline_id, Some(parent_pipeline_id));
        let pipeline = Pipeline::new_already_spawned(
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            None,
            script_sender,
            group,
            self.paint_proxy.clone(),
            webview_hidden,
            load_info.load_data,
        );

        page_policies::open(new_pipeline_id, Some(parent_pipeline_id), Some(parent_pipeline_id));

        assert!(!self.pipelines.contains_key(&new_pipeline_id));
        self.pipelines.insert(new_pipeline_id, pipeline);

        // Per <https://html.spec.whatwg.org/multipage/#initialize-the-navigable>
        // we want to set the session history entry directly instead of adding
        // a pending operation.
        self.new_browsing_context(
            browsing_context_id,
            webview_id,
            new_pipeline_id,
            Some(parent_pipeline_id),
            load_info.viewport_details,
            is_private,
            is_parent_secure,
            parent_upgrade_insecure_navigations_set,
        );
    }

    /// Sanderling: tells the embedder which tabs are on their way to another page. The load status is
    /// that of the page which is still there.
    fn notify_leaving(&mut self) {
        for (webview_id, webview) in self.webviews.iter_mut() {
            let is_leaving = webview.is_leaving();
            if is_leaving != webview.was_leaving {
                webview.was_leaving = is_leaving;
                self.constellation_to_embedder_proxy
                    .send(ConstellationToEmbedderMsg::IsLeaving(*webview_id, is_leaving));
            }
        }
    }

    /// Sanderling: tells the embedder when a tab has another page, before anything that the page asks
    /// for.
    fn notify_page_changed(&self, webview_id: WebViewId, browsing_context_id: BrowsingContextId) {
        if browsing_context_id == webview_id {
            self.constellation_to_embedder_proxy
                .send(ConstellationToEmbedderMsg::PageChanged(webview_id));
        }
    }

    /// Sanderling: whether a page is the one of the whole tab, and not one in a frame.
    fn is_top_level_pipeline(&self, webview_id: WebViewId, pipeline_id: PipelineId) -> bool {
        self.pipelines
            .get(&pipeline_id)
            .is_some_and(|pipeline| pipeline.browsing_context_id == webview_id)
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_script_new_auxiliary(&mut self, load_info: AuxiliaryWebViewCreationRequest) {
        let AuxiliaryWebViewCreationRequest {
            load_data,
            opener_webview_id,
            opener_pipeline_id,
            url,
            response_sender,
        } = load_info;
        // Sanderling: the page is checked to be one of that process, but the tab is only what the
        // process says, and the embedder decides by it.
        if self
            .pipelines
            .get(&opener_pipeline_id)
            .is_none_or(|pipeline| pipeline.webview_id != opener_webview_id)
        {
            let _ = response_sender.send(None);
            return;
        }
        // Sanderling: a frame says itself whether the user has clicked in it. A click anywhere
        // counts for the page of the whole tab too, which does not hear about those in frames that
        // another thread runs. The embedder knows whether there was one at all.
        let has_activation = load_data.has_transient_activation ||
            self.is_top_level_pipeline(opener_webview_id, opener_pipeline_id);

        // Sanderling: there is nothing to show in a window.
        if let Some(url) = url.as_ref().filter(|url| leads_outside(url.as_url())) {
            self.tell_of_outside_link(
                opener_webview_id,
                opener_pipeline_id,
                url,
                &load_data.load_origin,
            );
            let _ = response_sender.send(None);
            return;
        }

        let Some(browsing_context_group) =
            self.pipelines.get(&opener_pipeline_id).map(|opener| opener.group.clone())
        else {
            warn!("Opener ({opener_pipeline_id:?}) not found for new auxiliary WebView");
            let _ = response_sender.send(None);
            return;
        };

        let Some((webview_id_sender, webview_id_receiver)) = generic_channel::channel() else {
            warn!("Failed to create channel");
            let _ = response_sender.send(None);
            return;
        };
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::AllowOpeningWebView(
                opener_webview_id,
                url,
                has_activation,
                webview_id_sender,
            ));
        let NewWebViewDetails {
            webview_id: new_webview_id,
            viewport_details,
            user_content_manager_id,
            ..
        } = match webview_id_receiver.recv() {
            Ok(Some(new_webview_details)) => new_webview_details,
            Ok(None) | Err(_) => {
                let _ = response_sender.send(None);
                return;
            },
        };
        let new_browsing_context_id = BrowsingContextId::from(new_webview_id);

        let (script_sender, opener_browsing_context_id) =
            match self.pipelines.get(&opener_pipeline_id) {
                Some(pipeline) => (pipeline.event_loop.clone(), pipeline.browsing_context_id),
                None => {
                    return warn!(
                        "{}: Auxiliary loaded url in closed iframe pipeline",
                        opener_pipeline_id
                    );
                },
            };
        let (is_opener_private, is_opener_secure, opener_upgrade_insecure_navigations_set) =
            match self.browsing_contexts.get(&opener_browsing_context_id) {
                Some(ctx) => (
                    ctx.is_private,
                    ctx.inherited_secure_context,
                    ctx.upgrade_insecure_navigations_set.clone(),
                ),
                None => {
                    return warn!(
                        "{}: New auxiliary {} loaded in closed opener browsing context",
                        opener_browsing_context_id, new_browsing_context_id,
                    );
                },
            };
        let new_pipeline_id = PipelineId::new();
        let pipeline = Pipeline::new_already_spawned(
            new_pipeline_id,
            new_browsing_context_id,
            new_webview_id,
            Some(opener_browsing_context_id),
            script_sender,
            browsing_context_group.clone(),
            self.paint_proxy.clone(),
            // New auxiliary WebViews start out as visible. The embedder can still
            // hide it with an explicit call to `WebView::hide()` in which case a
            // followup message will arrive to the Constellation to hide it.
            false, /* hidden */
            load_data,
        );
        page_policies::open(new_pipeline_id, None, Some(opener_pipeline_id));
        page_policies::settle_privacy_control(new_pipeline_id, Some(opener_pipeline_id));
        let _ = response_sender.send(Some(AuxiliaryWebViewCreationResponse {
            new_webview_id,
            new_pipeline_id,
            user_content_manager_id,
        }));

        assert!(!self.pipelines.contains_key(&new_pipeline_id));
        self.pipelines.insert(new_pipeline_id, pipeline);

        let mut new_webview = ConstellationWebView::new(
            new_webview_id,
            browsing_context_group,
            new_browsing_context_id,
            user_content_manager_id,
        );

        // Inherit the opener's theme, which is also what script does. This
        // ensures that the two states are in sync.
        let opener_theme = self
            .webviews
            .get(&opener_webview_id)
            .map_or(Theme::Light, |webview| webview.theme());
        new_webview.set_theme(opener_theme);

        // Per <https://html.spec.whatwg.org/multipage/#initialize-the-navigable>
        // we want to set the session history entry directly instead of adding
        // a pending operation.
        self.webviews.insert(new_webview_id, new_webview);
        self.new_browsing_context(
            new_browsing_context_id,
            new_webview_id,
            new_pipeline_id,
            None,
            viewport_details,
            is_opener_private,
            is_opener_secure,
            opener_upgrade_insecure_navigations_set,
        );
        self.set_frame_tree_for_webview(new_webview_id);
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_refresh_cursor(&self, pipeline_id: PipelineId) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return;
        };

        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::RefreshCursor(pipeline_id))
        {
            warn!("Could not send RefreshCursor message to pipeline: {error:?}");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_change_running_animations_state(
        &mut self,
        pipeline_id: PipelineId,
        animation_state: AnimationState,
    ) {
        match animation_state {
            AnimationState::AnimationCallbacksPresent => {
                self.handle_change_document_animation_frame_provider_state(pipeline_id, true);
            },
            AnimationState::AnimationCallbacksAbsent => {
                self.handle_change_document_animation_frame_provider_state(pipeline_id, false);
            },
            AnimationState::AnimationsPresent | AnimationState::NoAnimationsPresent => {
                if let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) &&
                    pipeline.animation_state != animation_state
                {
                    pipeline.animation_state = animation_state;
                    self.paint_proxy
                        .send(PaintMessage::ChangeRunningAnimationsState(
                            pipeline.webview_id,
                            pipeline_id,
                            animation_state,
                        ))
                }
            },
        }
    }

    fn send_animation_frame_callbacks_state_if_changed(&mut self, pipeline_id: PipelineId) {
        let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) else {
            return;
        };

        // Paint only tracks per-pipeline callback state.
        let callbacks_active =
            pipeline.document_callbacks_active || !pipeline.worker_callbacks_active.is_empty();
        if pipeline.last_callbacks_active_sent_to_paint == callbacks_active {
            return;
        }

        pipeline.last_callbacks_active_sent_to_paint = callbacks_active;
        let animation_state = if callbacks_active {
            AnimationState::AnimationCallbacksPresent
        } else {
            AnimationState::AnimationCallbacksAbsent
        };

        self.paint_proxy
            .send(PaintMessage::ChangeRunningAnimationsState(
                pipeline.webview_id,
                pipeline_id,
                animation_state,
            ));
    }

    fn handle_change_document_animation_frame_provider_state(
        &mut self,
        pipeline_id: PipelineId,
        active: bool,
    ) {
        let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) else {
            return;
        };

        if pipeline.document_callbacks_active == active {
            return;
        }

        pipeline.document_callbacks_active = active;
        self.send_animation_frame_callbacks_state_if_changed(pipeline_id);
    }

    fn handle_register_worker_animation_frame_provider(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        worker_id: WorkerId,
        sender: GenericSender<WorkerAnimationFrameTick>,
    ) {
        if !self.pipelines.contains_key(&pipeline_id) {
            debug!(
                "Ignoring worker animation frame provider for closed pipeline: worker={worker_id:?}, pipeline={pipeline_id:?} ---->",
            );
            return;
        }

        debug!(
            "Registering worker animation frame provider: worker={worker_id:?}, pipeline={pipeline_id:?}---->",
        );
        self.worker_animation_frame_providers.insert(
            worker_id,
            WorkerAnimationFrameProvider {
                webview_id,
                pipeline_id,
                sender,
                tick_pending: false,
            },
        );
    }

    fn handle_unregister_worker_animation_frame_provider(&mut self, worker_id: WorkerId) {
        let Some(provider) = self.worker_animation_frame_providers.remove(&worker_id) else {
            return;
        };

        debug!(
            "Unregistering worker animation frame provider: worker={worker_id:?}, pipeline={:?}",
            provider.pipeline_id,
        );
        if let Some(pipeline) = self.pipelines.get_mut(&provider.pipeline_id) {
            pipeline.worker_callbacks_active.remove(&worker_id);
        }
        self.send_animation_frame_callbacks_state_if_changed(provider.pipeline_id);
    }

    fn remove_worker_animation_frame_providers_for_pipeline(&mut self, pipeline_id: PipelineId) {
        let worker_ids = self
            .worker_animation_frame_providers
            .iter()
            .filter_map(|(worker_id, provider)| {
                (provider.pipeline_id == pipeline_id).then_some(*worker_id)
            })
            .collect::<Vec<_>>();

        if worker_ids.is_empty() {
            return;
        }

        for worker_id in &worker_ids {
            self.worker_animation_frame_providers.remove(worker_id);
        }

        if let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) {
            let mut changed = false;
            for worker_id in &worker_ids {
                changed |= pipeline.worker_callbacks_active.remove(worker_id);
            }
            if changed {
                self.send_animation_frame_callbacks_state_if_changed(pipeline_id);
            }
        }
    }

    fn handle_change_worker_animation_frame_provider_state(
        &mut self,
        pipeline_id: PipelineId,
        worker_id: WorkerId,
        active: bool,
    ) {
        let Some(provider) = self.worker_animation_frame_providers.get_mut(&worker_id) else {
            return;
        };
        let provider_pipeline_id = provider.pipeline_id;
        let provider_webview_id = provider.webview_id;
        if provider_pipeline_id != pipeline_id {
            warn!("Worker animation frame state arrived for an unexpected pipeline --->");
            return;
        }
        let tick_was_pending = std::mem::take(&mut provider.tick_pending);

        if !self.pipelines.contains_key(&pipeline_id) {
            debug!(
                "Removing worker animation frame provider for closed pipeline: worker={worker_id:?}, pipeline={pipeline_id:?}",
            );
            self.worker_animation_frame_providers.remove(&worker_id);
            return;
        }

        let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) else {
            return;
        };

        let changed = if active {
            pipeline.worker_callbacks_active.insert(worker_id)
        } else {
            pipeline.worker_callbacks_active.remove(&worker_id)
        };
        debug!(
            "Worker animation frame provider state: worker={worker_id:?}, pipeline={pipeline_id:?}, active={active}, changed={changed}",
        );
        if changed {
            self.send_animation_frame_callbacks_state_if_changed(pipeline_id);
        } else if active && tick_was_pending {
            // Worker only rAF may not produce a display list so request a frame
            // for the next refresh-driver tick.
            self.paint_proxy
                .send(PaintMessage::GenerateFrame(vec![provider_webview_id]));
        }
    }

    fn deliver_rendering_opportunity_to_worker(&mut self, worker_id: WorkerId) {
        let mut send_failed = false;
        {
            let Some(provider) = self.worker_animation_frame_providers.get_mut(&worker_id) else {
                return;
            };
            if provider.tick_pending {
                debug!("Skipping pending rendering opportunity: worker={worker_id:?}");
                return;
            }
            if provider.sender.send(WorkerAnimationFrameTick).is_err() {
                send_failed = true;
            } else {
                debug!("Delivered rendering opportunity: worker={worker_id:?}");
                provider.tick_pending = true;
            }
        }

        if send_failed {
            self.handle_unregister_worker_animation_frame_provider(worker_id);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#rendering-opportunity>
    #[servo_tracing::instrument(skip_all)]
    fn handle_tick_animation(&mut self, webview_ids: Vec<WebViewId>) {
        let mut animating_event_loops = HashSet::new();
        let mut animating_workers = FxHashSet::default();

        for webview_id in webview_ids.iter() {
            for browsing_context in self.fully_active_browsing_contexts_iter(*webview_id) {
                let Some(pipeline) = self.pipelines.get(&browsing_context.pipeline_id) else {
                    continue;
                };

                animating_workers.extend(pipeline.worker_callbacks_active.iter().copied());

                // Window rAF still follows the existing script-thread path.
                let event_loop = &pipeline.event_loop;
                if !animating_event_loops.contains(&event_loop.id()) {
                    // No error handling here. It's unclear what to do when this fails as the error isn't associated
                    // with a particular pipeline. In addition, the danger of not progressing animations is pretty
                    // low, so it's probably safe to ignore this error and handle the crashed ScriptThread on
                    // some other message.
                    let _ = event_loop
                        .send(ScriptThreadMessage::TickAllAnimations(webview_ids.clone()));
                    animating_event_loops.insert(event_loop.id());
                }
            }
        }

        // Step 6.1.2 runs on the worker event loop; constellation only sends
        // tick messages for workers active on this refresh tick.
        for worker_id in animating_workers {
            let Some(provider) = self.worker_animation_frame_providers.get(&worker_id) else {
                error!(
                    "No animation frame provider found for active worker: worker={worker_id:?}, webviews={webview_ids:?}",
                );
                continue;
            };
            if webview_ids.contains(&provider.webview_id) {
                self.deliver_rendering_opportunity_to_worker(worker_id);
            } else {
                error!(
                    "Worker animation frame provider's WebView is not part of the current refresh tick: worker={worker_id:?}, provider_webview={:?}, webviews={webview_ids:?}",
                    provider.webview_id,
                );
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_no_longer_waiting_on_asynchronous_image_updates(
        &mut self,
        pipeline_ids: Vec<PipelineId>,
    ) {
        for pipeline_id in pipeline_ids.into_iter() {
            if let Some(pipeline) = self.pipelines.get(&pipeline_id) {
                let _ = pipeline.event_loop.send(
                    ScriptThreadMessage::NoLongerWaitingOnAsychronousImageUpdates(pipeline_id),
                );
            }
        }
    }

    /// Sanderling: a page wants to go to an address that is for another app, or to open a window for
    /// it.
    fn tell_of_outside_link(
        &self,
        webview: WebViewId,
        page: PipelineId,
        url: &ServoUrl,
        origin: &LoadOrigin,
    ) {
        let is_in_frame = !self.is_top_level_pipeline(webview, page);
        let app_links = page_policies::app_links(page);
        if app_links == AppLinks::Never {
            return;
        }
        let from = match origin {
            LoadOrigin::Script(origin) => origin.immutable().clone(),
            LoadOrigin::Constellation | LoadOrigin::WebDriver => ImmutableOrigin::new_opaque(),
        };
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::OutsideLink(
                webview,
                OutsideLink {
                    url: url.clone(),
                    from,
                    is_in_frame,
                    needs_press: app_links == AppLinks::AfterPress,
                },
            ));
    }

    /// Schedule a navigation(via load_url).
    /// 1: Ask the embedder for permission.
    /// 2: Store the details of the navigation, pending approval from the embedder.
    #[servo_tracing::instrument(skip_all)]
    fn schedule_navigation(
        &mut self,
        webview_id: WebViewId,
        source_id: PipelineId,
        load_data: LoadData,
        history_handling: NavigationHistoryBehavior,
        target_snapshot_params: TargetSnapshotParams,
    ) {
        // Sanderling: the page stays, also while it is still loading. The network code does this for
        // frames, after the policies of the page around them, and for redirects.
        if leads_outside(load_data.url.as_url()) && self.is_top_level_pipeline(webview_id, source_id) {
            return self.tell_of_outside_link(
                webview_id,
                source_id,
                &load_data.url,
                &load_data.load_origin,
            );
        }

        // Changed for Sanderling: Servo dropped the address if the page still waited for the answer
        // to another one, so a second click did nothing while the embedder was busy.
        self.last_navigation_request_id.0 += 1;
        let request_id = self.last_navigation_request_id;
        let pending = self
            .pending_approval_navigations
            .entry(source_id)
            .or_default();
        if pending.len() == MOST_PENDING_APPROVALS {
            pending.remove(0);
        }
        let is_plain = load_data.method == Method::GET &&
            load_data.data.is_none() &&
            history_handling == NavigationHistoryBehavior::Push;
        pending.push(PendingApprovalNavigation {
            request_id,
            load_data: load_data.clone(),
            history_behaviour: history_handling,
            target_snapshot_params,
        });

        if load_data.is_initial_about_blank {
            assert_eq!(load_data.url.as_str(), "about:blank");
            // The initial about:blank is not a navigation; the embedder only
            // cares about a navigation that follows it.
            self.handle_allow_navigation_response(source_id, request_id, true);
        } else {
            // Allow the embedder to handle the url itself
            let is_top_level = self.is_top_level_pipeline(webview_id, source_id);
            self.constellation_to_embedder_proxy.send(
                ConstellationToEmbedderMsg::AllowNavigationRequest(
                    webview_id,
                    source_id,
                    request_id,
                    load_data.url,
                    is_top_level,
                    is_plain,
                ),
            );
        }
    }

    /// Perform a navigation previously requested by script, if approved by the embedder.
    /// If there is already a pending page (self.pending_changes), it is overridden.
    ///
    /// Changed for Sanderling: an answer counts for the address that it was asked for, and for no
    /// other. The newest address that is allowed wins: older ones are forgotten with it, whatever
    /// their answers. A refused one leaves the others alone.
    fn handle_allow_navigation_response(
        &mut self,
        pipeline_id: PipelineId,
        request_id: NavigationRequestId,
        allowed: bool,
    ) {
        let mut pending = None;
        let mut are_others_pending = false;
        if let Entry::Occupied(mut entry) = self.pending_approval_navigations.entry(pipeline_id) {
            let requests = entry.get_mut();
            if let Some(index) = requests
                .iter()
                .position(|request| request.request_id == request_id)
            {
                pending = if allowed {
                    requests.drain(..=index).next_back()
                } else {
                    Some(requests.remove(index))
                };
            }
            are_others_pending = !requests.is_empty();
            if !are_others_pending {
                entry.remove();
            }
        }

        let webview_id = match self.pipelines.get(&pipeline_id) {
            Some(pipeline) => pipeline.webview_id,
            None => return warn!("{}: Attempted to navigate after closure", pipeline_id),
        };

        match pending {
            Some(pending) => {
                if allowed {
                    self.load_url(
                        webview_id,
                        pipeline_id,
                        pending.load_data,
                        pending.history_behaviour,
                        pending.target_snapshot_params,
                    );
                } else if !are_others_pending {
                    let pipeline_is_top_level_pipeline = self
                        .browsing_contexts
                        .get(&BrowsingContextId::from(webview_id))
                        .is_some_and(|ctx| ctx.pipeline_id == pipeline_id);
                    if pipeline_is_top_level_pipeline && !self.webview_is_navigating(webview_id) {
                        self.send_webdriver_load_status(
                            webview_id,
                            WebDriverLoadStatus::NavigationStop,
                        );
                    }
                    // If the navigation is refused, and this concerns an iframe,
                    // we need to take it out of it's "delaying-load-events-mode".
                    // https://html.spec.whatwg.org/multipage/#delaying-load-events-mode
                    if !pipeline_is_top_level_pipeline {
                        self.send_message_to_pipeline(
                            pipeline_id,
                            ScriptThreadMessage::StopDelayingLoadEventsMode(pipeline_id),
                            "Attempted to navigate after closure",
                        );
                    }
                }
            },
            None => {
                warn!(
                    "{}: AllowNavigationResponse for unknown request",
                    pipeline_id
                )
            },
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn load_url(
        &mut self,
        webview_id: WebViewId,
        source_id: PipelineId,
        mut load_data: LoadData,
        history_handling: NavigationHistoryBehavior,
        target_snapshot_params: TargetSnapshotParams,
    ) -> Option<PipelineId> {
        debug!(
            "{}: Loading ({}replacing): {}",
            source_id,
            match history_handling {
                NavigationHistoryBehavior::Push => "not ",
                NavigationHistoryBehavior::Replace => "",
                NavigationHistoryBehavior::Auto => "unsure if ",
            },
            load_data.url,
        );
        // If this load targets an iframe, its framing element may exist
        // in a separate script thread than the framed document that initiated
        // the new load. The framing element must be notified about the
        // requested change so it can update its internal state.
        //
        // If replace is true, the current entry is replaced instead of a new entry being added.
        let (browsing_context_id, opener) = match self.pipelines.get(&source_id) {
            Some(pipeline) => (pipeline.browsing_context_id, pipeline.opener),
            None => {
                warn!("{}: Loaded after closure", source_id);
                return None;
            },
        };
        let (
            viewport_details,
            pipeline_id,
            parent_pipeline_id,
            is_private,
            upgrade_insecure_navigations_set,
        ) = match self.browsing_contexts.get(&browsing_context_id) {
            Some(ctx) => (
                ctx.viewport_details,
                ctx.pipeline_id,
                ctx.parent_pipeline_id,
                ctx.is_private,
                ctx.upgrade_insecure_navigations_set.clone(),
            ),
            None => {
                // This should technically never happen (since `load_url` is
                // only called on existing browsing contexts), but we prefer to
                // avoid `expect`s or `unwrap`s in `Constellation` to ward
                // against future changes that might break things.
                warn!(
                    "{}: Loaded url in closed {}",
                    source_id, browsing_context_id,
                );
                return None;
            },
        };

        load_data.inherited_upgrade_insecure_navigations_set = upgrade_insecure_navigations_set;
        load_data.replaces_entry = history_handling == NavigationHistoryBehavior::Replace;

        #[cfg(feature = "devtools")]
        if let Some(ref chan) = self.devtools_sender {
            let state = NavigationState::Start(load_data.url.clone());
            let _ = chan.send(DevtoolsControlMsg::FromScript(
                ScriptToDevtoolsControlMsg::Navigate(browsing_context_id, state),
            ));
        }

        match parent_pipeline_id {
            Some(parent_pipeline_id) => {
                self.navigate_iframe(
                    parent_pipeline_id,
                    browsing_context_id,
                    load_data,
                    history_handling,
                    target_snapshot_params,
                );
                None
            },
            None => {
                if self.get_activity(source_id) == DocumentActivity::Inactive {
                    // Disregard this load if the navigating pipeline is not actually
                    // active. This could be caused by a delayed navigation (eg. from
                    // a timer) or a race between multiple navigations (such as an
                    // onclick handler on an anchor element).
                    return None;
                }

                // Create the new pipeline

                let replace = if history_handling == NavigationHistoryBehavior::Replace {
                    Some(NeedsToReload::No(pipeline_id))
                } else {
                    None
                };

                let new_pipeline_id = PipelineId::new();
                // Report the navigation before creating the pipeline.
                self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStart);
                self.new_pipeline(
                    new_pipeline_id,
                    browsing_context_id,
                    webview_id,
                    None,
                    opener,
                    viewport_details,
                    load_data,
                    is_private,
                    target_snapshot_params,
                    None,
                );

                // Sanderling: the latest navigation wins, as for frames in
                // `handle_script_loaded_url_in_iframe_msg`. Otherwise links and addresses do
                // nothing for as long as a slow server takes to answer.
                let mut superseded = Vec::new();
                if let Some(webview) = self.webviews.get_mut(&webview_id) {
                    superseded =
                        webview.remove_pending_changes_for_browsing_context_id(browsing_context_id);
                    webview.add_pending_change(SessionHistoryChange {
                        webview_id,
                        browsing_context_id,
                        new_pipeline_id,
                        replace,
                        // `load_url` is always invoked on an existing browsing context.
                        new_browsing_context_info: None,
                        viewport_details,
                    });
                } else {
                    warn!("Could not find WebView for URL load: ({webview_id:?})");
                }
                for change in superseded {
                    self.close_pipeline(change.new_pipeline_id, DiscardBrowsingContext::No);
                }

                Some(new_pipeline_id)
            },
        }
    }

    /// Sanderling: the embedder goes elsewhere in a tab whose first page has not come yet. The new
    /// page becomes the first one, so there is nothing to go back to.
    fn load_another_first_page(&mut self, webview_id: WebViewId, load_data: LoadData) {
        let Some(change) = self.webviews.get(&webview_id).and_then(|webview| {
            let mut changes = webview.pending_changes.iter();
            changes.find(|change| change.browsing_context_id == webview_id)
        }) else {
            return warn!("{webview_id}: LoadUrl for unknown browsing context");
        };
        let change = change.clone();
        let old_pipeline_id = change.new_pipeline_id;
        let is_private = change
            .new_browsing_context_info
            .as_ref()
            .is_some_and(|info| info.is_private);

        let new_pipeline_id = PipelineId::new();
        self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStart);
        self.new_pipeline(
            new_pipeline_id,
            change.browsing_context_id,
            webview_id,
            None,
            None,
            change.viewport_details,
            load_data,
            is_private,
            TargetSnapshotParams::default(),
            None,
        );
        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.replace_pending_change(change, new_pipeline_id);
        }
        self.close_pipeline(old_pipeline_id, DiscardBrowsingContext::No);
    }

    /// Sanderling: a page that is still loading was redirected to another site, which belongs in
    /// another process. Loads the new address in place of the page. What the page's process says
    /// about it is not needed, and nobody has to allow it, as with other redirects.
    fn follow_redirect(
        &mut self,
        webview_id: WebViewId,
        source_id: PipelineId,
        redirect: PageRedirect,
    ) {
        let Some(change) = self.webviews.get(&webview_id).and_then(|webview| {
            let mut changes = webview.pending_changes.iter();
            changes.find(|change| change.new_pipeline_id == source_id)
        }) else {
            return warn!("{source_id}: Redirected after it was opened or closed");
        };
        let change = change.clone();
        let Some(source) = self.pipelines.get(&source_id) else {
            return warn!("{source_id}: Redirected after closure");
        };
        let opener = source.opener;
        let target_snapshot_params = source.target_snapshot_params;
        let frame_name = source.frame_name.clone();
        let mut load_data = source.load_data.clone();

        let browsing_context_id = change.browsing_context_id;
        let new_info = change.new_browsing_context_info.as_ref();
        let (parent_pipeline_id, is_private) =
            match (new_info, self.browsing_contexts.get(&browsing_context_id)) {
                (Some(info), _) => (info.parent_pipeline_id, info.is_private),
                (_, Some(context)) => (context.parent_pipeline_id, context.is_private),
                (None, None) => return warn!("{browsing_context_id}: Redirected after closure"),
            };

        if redirect.url.scheme() == EXTENSION_SCHEME {
            // The extension has sent the page there, so this is like a page that the embedder opens.
            load_data.load_origin = LoadOrigin::Constellation;
        }
        load_data.url = redirect.url;
        load_data.referrer = redirect
            .referrer
            .map_or(Referrer::NoReferrer, Referrer::ReferrerUrl);
        load_data.referrer_policy = redirect.referrer_policy;
        load_data.headers.remove(AUTHORIZATION);
        if redirect.keeps_body {
            if let Some(body) = &mut load_data.data {
                body.extract_source();
            }
        } else {
            load_data.method = Method::GET;
            load_data.data = None;
            remove_body_headers(&mut load_data.headers);
        }
        self.redirected_urls
            .insert(browsing_context_id, (source_id, redirect.url_list));

        // The parent of a frame has to know of its new page, as in `load_url`. What it answers
        // replaces the change.
        if let Some(parent_pipeline_id) = parent_pipeline_id &&
            !matches!(change.replace, Some(NeedsToReload::Yes(..)))
        {
            let history_handling = match change.replace {
                Some(_) => NavigationHistoryBehavior::Replace,
                None => NavigationHistoryBehavior::Push,
            };
            return self.navigate_iframe(
                parent_pipeline_id,
                browsing_context_id,
                load_data,
                history_handling,
                target_snapshot_params,
            );
        }

        let new_pipeline_id = PipelineId::new();
        self.new_pipeline(
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            parent_pipeline_id,
            opener,
            change.viewport_details,
            load_data,
            is_private,
            target_snapshot_params,
            frame_name,
        );
        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.replace_pending_change(change, new_pipeline_id);
        }
        self.close_pipeline(source_id, DiscardBrowsingContext::No);
    }

    /// Sanderling: the answer for a page of a whole tab has come, and with `Cross-Origin-Opener-Policy`
    /// that page or the one before it has asked not to have anything to do with the other's windows.
    /// So the page gets a new group. If its process has not had any other page, it stays there.
    /// Otherwise it goes on in a new process, which takes the answer over.
    ///
    /// <https://html.spec.whatwg.org/multipage/#obtain-browsing-context-navigation>
    fn handle_opener_policy(&mut self, question: opener_policy::Question) {
        let source_id = question.page;
        let Some(source) = self.pipelines.get(&source_id) else {
            return;
        };
        let webview_id = source.webview_id;
        let Some(change) = self.webviews.get(&webview_id).and_then(|webview| {
            let mut changes = webview.pending_changes.iter();
            changes.find(|change| change.new_pipeline_id == source_id)
        }) else {
            return debug!("{source_id}: Answered after it was opened or closed");
        };
        let change = change.clone();
        let host = event_loop_host(&question.url.origin());
        let group = BrowsingContextGroupRef::default();
        group.borrow_mut().debugger = source.group.borrow().debugger;

        // The page has been told of these already.
        let knows_others = source.opener.is_some() || source.frame_name.is_some();
        if !knows_others &&
            source.event_loop.is_only_for(source_id) &&
            let Some(host) = &host
        {
            let event_loop = source.event_loop.clone();
            let is_it = |kept: &mut Weak<EventLoop>| {
                kept.upgrade().is_none_or(|kept| Rc::ptr_eq(&kept, &event_loop))
            };
            let mut before = source.group.borrow_mut();
            before.event_loops.extract_if(|_, kept| is_it(kept)).for_each(drop);
            drop(before);
            self.set_event_loop(&event_loop, host.clone(), &group);
            if let Some(pipeline) = self.pipelines.get_mut(&source_id) {
                pipeline.group = group;
            }
            let _ = question.answer.send(opener_policy::Decision::Stay);
            return;
        }

        let target_snapshot_params = source.target_snapshot_params;
        let mut load_data = source.load_data.clone();
        load_data.url = question.url;
        if question.is_plain {
            load_data.method = Method::GET;
            load_data.data = None;
            remove_body_headers(&mut load_data.headers);
        }
        let browsing_context_id = change.browsing_context_id;
        let new_info = change.new_browsing_context_info.as_ref();
        let is_private = match (new_info, self.browsing_contexts.get(&browsing_context_id)) {
            (Some(info), _) => info.is_private,
            (_, Some(context)) => context.is_private,
            (None, None) => return warn!("{browsing_context_id}: Answered after closure"),
        };

        let new_pipeline_id = PipelineId::new();
        self.new_groups.insert(new_pipeline_id, group);
        page_policies::take_over(new_pipeline_id, source_id);
        opener_policy::expect(new_pipeline_id, question.answer);
        self.new_pipeline(
            new_pipeline_id,
            browsing_context_id,
            webview_id,
            None,
            None,
            change.viewport_details,
            load_data,
            is_private,
            target_snapshot_params,
            None,
        );
        if !self.pipelines.contains_key(&new_pipeline_id) {
            // It could not start, and the tab has been told so.
            self.new_groups.remove(&new_pipeline_id);
            page_policies::forget(new_pipeline_id);
            opener_policy::forget(new_pipeline_id);
            return;
        }
        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.replace_pending_change(change, new_pipeline_id);
        }
        self.close_pipeline(source_id, DiscardBrowsingContext::No);
    }

    /// Sanderling: another page has taken the place of this one in a tab. If it is of another group,
    /// scripts of this one's see the window as closed.
    fn note_change_of_group(&mut self, old_pipeline_id: PipelineId, new_pipeline_id: PipelineId) {
        let (Some(old), Some(new)) = (
            self.pipelines.get(&old_pipeline_id),
            self.pipelines.get(&new_pipeline_id),
        ) else {
            return;
        };
        if Rc::ptr_eq(&old.group, &new.group) || old.browsing_context_id != old.webview_id {
            return;
        }
        for (page, is_closed) in [(old, true), (new, false)] {
            let group = page.group.borrow();
            let others = group.event_loops.values().filter_map(Weak::upgrade);
            for event_loop in others.chain([page.event_loop.clone()]) {
                let message =
                    ScriptThreadMessage::SetWindowIsElsewhere(old.browsing_context_id, is_closed);
                if let Err(error) = event_loop.send(message) {
                    warn!("Could not tell of a window that has gone elsewhere: {error}");
                }
            }
        }
        let group = new.group.clone();
        if let Some(webview) = self.webviews.get_mut(&new.webview_id) {
            webview.set_browsing_context_group(group);
        }
    }

    /// Finds the script thread for the pipeline containing the iframe and issues an iframe load
    /// through there.
    fn navigate_iframe(
        &mut self,
        parent_pipeline_id: PipelineId,
        browsing_context_id: BrowsingContextId,
        load_data: LoadData,
        history_handling: NavigationHistoryBehavior,
        target_snapshot_params: TargetSnapshotParams,
    ) {
        let Some(parent_pipeline) = self.pipelines.get(&parent_pipeline_id) else {
            return warn!("{parent_pipeline_id}: Child loaded after closure");
        };
        let event_loop = &parent_pipeline.event_loop;
        event_loop.add_frame_load(browsing_context_id, &load_data);
        let result = event_loop.send(ScriptThreadMessage::NavigateIframe(
            parent_pipeline_id,
            browsing_context_id,
            load_data,
            history_handling,
            target_snapshot_params,
        ));
        if let Err(error) = result {
            self.handle_send_error(parent_pipeline_id, error);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_abort_load_url_msg(&mut self, webview_id: WebViewId, new_pipeline_id: PipelineId) {
        let Some(change) = self
            .webviews
            .get_mut(&webview_id)
            .and_then(|webview| webview.remove_pending_change_for_pipeline(new_pipeline_id))
        else {
            return;
        };

        // Added for Sanderling: the page around a frame goes on without it. A frame whose server
        // answers "204 No Content", as those that only count visits do, held its `load` event back
        // for good.
        if change.browsing_context_id != BrowsingContextId::from(webview_id) {
            self.handle_subframe_load_finished(new_pipeline_id, true, false);
        }

        self.close_pipeline(new_pipeline_id, DiscardBrowsingContext::No);

        if change.browsing_context_id == BrowsingContextId::from(webview_id) &&
            !self.webview_is_navigating(webview_id)
        {
            self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStop);
        }

        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.send_screenshot_readiness_requests_to_pipelines(
                &self.browsing_contexts,
                &self.pipelines,
            );
        };
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_load_finished_message(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        aborted: bool,
        initial_about_blank: bool,
    ) {
        debug!("Load finished in {pipeline_id:?} aborted={aborted}");

        if let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) {
            pipeline.load_finished = true;
            if !aborted {
                pipeline.completely_loaded = true;
            }
        }

        // We need to make sure the pipeline that has finished loading is the current
        // pipeline and that no pending pipeline will replace the current one.
        let pipeline_is_top_level_pipeline = self
            .browsing_contexts
            .get(&BrowsingContextId::from(webview_id))
            .is_some_and(|ctx| ctx.pipeline_id == pipeline_id);
        if pipeline_is_top_level_pipeline {
            let is_private = self
                .browsing_contexts
                .get(&BrowsingContextId::from(webview_id))
                .is_some_and(|context| context.is_private);
            self.prepare_spare_event_loop(is_private);
            if !self.webview_is_navigating(webview_id) {
                self.send_webdriver_load_status(
                    webview_id,
                    if aborted {
                        WebDriverLoadStatus::NavigationStop
                    } else {
                        WebDriverLoadStatus::Complete
                    },
                );
            }
        } else {
            self.handle_subframe_load_finished(pipeline_id, aborted, initial_about_blank);
        }
    }

    /// Added for Sanderling: the history that this page is in, with its browsing context, as long as
    /// it is the current page there.
    fn history_of_page(
        &mut self,
        pipeline_id: PipelineId,
    ) -> Option<(BrowsingContextId, &mut JointSessionHistory)> {
        let pipeline = self.pipelines.get(&pipeline_id)?;
        let browsing_context_id = pipeline.browsing_context_id;
        if self.browsing_contexts.get(&browsing_context_id)?.pipeline_id != pipeline_id {
            return None;
        }
        let webview = self.webviews.get_mut(&pipeline.webview_id)?;
        Some((browsing_context_id, &mut webview.session_history))
    }

    /// Added for Sanderling: a new entry of the history for this page.
    fn place_of_page(&self, pipeline_id: PipelineId) -> Option<Place> {
        let pipeline = self.pipelines.get(&pipeline_id)?;
        // After redirects, only the page's own address tells the origin.
        let origin = match pipeline.url.origin() {
            origin @ ImmutableOrigin::Tuple(..) => origin,
            _ => pipeline.load_data.page_origin(),
        };
        Some(Place {
            entry: NavigationEntry {
                id: NavigationEntryId::new(),
                url: pipeline.url.clone(),
                document: pipeline_id,
                state: pipeline.load_data.navigation_state.clone(),
            },
            origin,
            is_initial_about_blank: pipeline.load_data.is_initial_about_blank,
        })
    }

    /// Step 4 of <https://html.spec.whatwg.org/multipage/#traverse-the-history-by-a-delta>
    ///
    /// This change appends a session history traversal to the session history traversal queue,
    /// which is stored as [`ConstellationWebView::history_traversal_request_queue`].
    ///
    /// See also: <https://html.spec.whatwg.org/multipage/#tn-session-history-traversal-queue>
    #[servo_tracing::instrument(skip_all)]
    fn handle_traverse_session_history_msg(
        &mut self,
        traversal_request: SessionHistoryTraversalRequest,
    ) {
        let webview_id = traversal_request.webview_id;
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            self.notify_embedder_of_completed_session_history_traversal_request(&traversal_request);
            return warn!("Ignoring history traversal in non-existent WebView ({webview_id:?}).");
        };

        webview
            .session_history_traversal_request_queue
            .push_back(traversal_request);
        // Report the traversal as a navigation before applying it: it may have to wait for a
        // previous traversal to finish, and nothing else reports its start.
        self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStart);
        self.apply_queued_session_history_traversal_requests(webview_id);
    }

    /// Apply the given [`HistoryTraversalRequest`], triggering the session history navigation.
    /// Return the same [`HistoryTraversalRequest`] when it completes immediately or is out
    /// of range, otherwise return `None` when it is still pending.
    fn apply_session_history_traversal_request(
        &mut self,
        traversal_request: SessionHistoryTraversalRequest,
    ) -> Option<SessionHistoryTraversalRequest> {
        let mut browsing_context_changes = FxHashMap::<BrowsingContextId, NeedsToReload>::default();
        let mut pipeline_changes =
            FxHashMap::<PipelineId, (Option<HistoryStateId>, ServoUrl)>::default();
        // Added for Sanderling: the entries that browsing contexts leave.
        let mut left_places = FxHashMap::<BrowsingContextId, Option<Place>>::default();
        let mut url_to_load = FxHashMap::<PipelineId, ServoUrl>::default();
        let webview_id = traversal_request.webview_id;

        {
            let Some(webview) = self.webviews.get_mut(&webview_id) else {
                warn!("Ignoring history traversal in non-existent WebView ({webview_id:?}).");
                return Some(traversal_request);
            };

            let (diffs, steps) = match traversal_request.direction {
                TraversalDirection::Forward(steps) => (&webview.session_history.future, steps),
                TraversalDirection::Back(steps) => (&webview.session_history.past, steps),
            };
            for diff in diffs.iter().rev().take(steps) {
                if let SessionHistoryDiff::BrowsingContext {
                    browsing_context_id,
                    ..
                } = diff
                {
                    left_places.insert(
                        *browsing_context_id,
                        webview.session_history.place(*browsing_context_id),
                    );
                }
            }

            match traversal_request.direction {
                TraversalDirection::Forward(forward) => {
                    let future_length = webview.session_history.future.len();
                    if future_length < forward {
                        warn!("Cannot traverse that far into the future.");
                        return Some(traversal_request);
                    }

                    for diff in webview
                        .session_history
                        .future
                        .drain(future_length - forward..)
                        .rev()
                    {
                        match diff {
                            SessionHistoryDiff::BrowsingContext {
                                browsing_context_id,
                                ref new_reloader,
                                ..
                            } => {
                                browsing_context_changes
                                    .insert(browsing_context_id, new_reloader.clone());
                            },
                            SessionHistoryDiff::Pipeline {
                                ref pipeline_reloader,
                                new_history_state_id,
                                ref new_url,
                                ..
                            } => match *pipeline_reloader {
                                NeedsToReload::No(pipeline_id) => {
                                    pipeline_changes.insert(
                                        pipeline_id,
                                        (Some(new_history_state_id), new_url.clone()),
                                    );
                                },
                                NeedsToReload::Yes(pipeline_id, ..) => {
                                    url_to_load.insert(pipeline_id, new_url.clone());
                                },
                            },
                        }
                        webview.session_history.past.push(diff);
                    }
                },
                TraversalDirection::Back(back) => {
                    let past_length = webview.session_history.past.len();
                    if past_length < back {
                        warn!("Cannot traverse that far into the past.");
                        return Some(traversal_request);
                    }

                    for diff in webview
                        .session_history
                        .past
                        .drain(past_length - back..)
                        .rev()
                    {
                        match diff {
                            SessionHistoryDiff::BrowsingContext {
                                browsing_context_id,
                                ref old_reloader,
                                ..
                            } => {
                                browsing_context_changes
                                    .insert(browsing_context_id, old_reloader.clone());
                            },
                            SessionHistoryDiff::Pipeline {
                                ref pipeline_reloader,
                                old_history_state_id,
                                ref old_url,
                                ..
                            } => match *pipeline_reloader {
                                NeedsToReload::No(pipeline_id) => {
                                    pipeline_changes.insert(
                                        pipeline_id,
                                        (old_history_state_id, old_url.clone()),
                                    );
                                },
                                NeedsToReload::Yes(pipeline_id, ..) => {
                                    url_to_load.insert(pipeline_id, old_url.clone());
                                },
                            },
                        }
                        webview.session_history.future.push(diff);
                    }
                },
            }
            for (browsing_context_id, from) in &left_places {
                webview
                    .session_history
                    .traversed(*browsing_context_id, from.clone());
            }
        }
        for (browsing_context_id, from) in left_places {
            let to = self
                .webviews
                .get(&webview_id)
                .and_then(|webview| webview.session_history.place(browsing_context_id));
            // Other origins must not hear where the user goes.
            if let (Some(from), Some(to)) = (from, to) &&
                from.origin == to.origin &&
                from.entry.document != to.entry.document &&
                self.pipelines.contains_key(&from.entry.document)
            {
                let id = from.entry.document;
                let msg = ScriptThreadMessage::LeavesByTraversal(id, to.entry.url, to.entry.id);
                self.send_message_to_pipeline(id, msg, "Left after closure");
            }
        }

        let pipelines_awaiting_activation: FxHashSet<_> = browsing_context_changes
            .drain()
            .filter_map(|(browsing_context_id, mut pipeline_reloader)| {
                if let NeedsToReload::Yes(pipeline_id, ref mut load_data) = pipeline_reloader &&
                    let Some(url) = url_to_load.get(&pipeline_id)
                {
                    load_data.url = url.clone();
                }
                // Added for Sanderling: a page that is still on its way here is not wanted any
                // more. It would take the place of the one that the user went to.
                let superseded = self
                    .webviews
                    .get_mut(&webview_id)
                    .map(|webview| {
                        webview.remove_pending_changes_for_browsing_context_id(browsing_context_id)
                    })
                    .unwrap_or_default();
                for change in superseded {
                    self.close_pipeline(change.new_pipeline_id, DiscardBrowsingContext::No);
                }
                self.activate_history_entry_in_browsing_context(
                    browsing_context_id,
                    pipeline_reloader,
                )
            })
            .collect();

        for (pipeline_id, (history_state_id, url)) in pipeline_changes.drain() {
            self.update_pipeline_history_state(pipeline_id, history_state_id, url);
        }

        self.notify_history_changed(webview_id);
        self.trim_history(webview_id);
        self.set_frame_tree_for_webview(webview_id);

        // The traversal finishes immediately when we are traversing within the same document
        // or between already live pipelines. Note that the script event loop may still be
        // completing these navigations asynchronously.
        if pipelines_awaiting_activation.is_empty() {
            return Some(traversal_request);
        }

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return Some(traversal_request);
        };
        webview.ongoing_history_traversal_request = Some(OngoingHistoryTraversalRequest {
            traversal_request,
            pipelines_awaiting_activation,
        });
        None
    }

    /// Finish any completed ongoing history traversal request from any active
    /// [`ConstellationWebView`] and trigger (and possibly finish) any other queued history
    /// traversals on that same `WebView` until there are no remaining completed ongoing history
    /// traversal requests.
    fn finish_completed_session_history_traversal_requests(&mut self) {
        while let Some(traversal_request) = self
            .webviews
            .values_mut()
            .find_map(|webview| webview.maybe_finish_ongoing_session_history_traversal_request())
        {
            let webview_id = traversal_request.webview_id;
            self.notify_embedder_of_completed_session_history_traversal_request(&traversal_request);

            // Apply any queued traversal first, so that a traversal started here is still
            // considered below.
            self.apply_queued_session_history_traversal_requests(webview_id);

            // 1. A traversal started above (implies a pipeline is created which has load)
            // 2. A document that is still loading
            // will clear the outstanding status itself.
            // Otherwise do it manually.
            if !self.webview_is_navigating(webview_id) {
                self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStop);
            }
        }
    }

    /// Whether this webview will report the end of a navigation itself.
    /// See [`ConstellationWebView::is_navigating`].
    fn webview_is_navigating(&self, webview_id: WebViewId) -> bool {
        let Some(webview) = self.webviews.get(&webview_id) else {
            return false;
        };
        let top_level_pipeline = self
            .browsing_contexts
            .get(&BrowsingContextId::from(webview_id))
            .and_then(|context| self.pipelines.get(&context.pipeline_id));
        webview.is_navigating(top_level_pipeline)
    }

    /// Notify the embedder that the given [`HistoryTraversalRequest`] is complete, if it was
    /// triggered by the embedder.
    fn notify_embedder_of_completed_session_history_traversal_request(
        &self,
        traversal_request: &SessionHistoryTraversalRequest,
    ) {
        if traversal_request.source == HistoryTraversalSource::Embedder {
            self.constellation_to_embedder_proxy.send(
                ConstellationToEmbedderMsg::HistoryTraversalComplete(
                    traversal_request.webview_id,
                    traversal_request.id.clone(),
                ),
            );
        }
    }

    /// If the [`ConstellationWebView`] with the given [`WebViewId`] does not have any
    /// ongoing traversal history request, apply the next queued request, if one exists.
    fn apply_next_queued_session_history_traversal_request(
        &mut self,
        webview_id: WebViewId,
    ) -> Option<SessionHistoryTraversalRequest> {
        let webview = self.webviews.get_mut(&webview_id)?;
        if webview.ongoing_history_traversal_request.is_some() {
            return None;
        }

        let traversal_request = webview
            .session_history_traversal_request_queue
            .pop_front()?;
        self.apply_session_history_traversal_request(traversal_request)
    }

    /// If the [`ConstellationWebView`] with the given [`WebViewId`] does not have any ongoing
    /// traversal history request, apply the next queued request and potentially finish it
    /// until there is either an ongoing history request or no more queued requests.
    fn apply_queued_session_history_traversal_requests(&mut self, webview_id: WebViewId) {
        let mut completed_any = false;
        while let Some(traversal_request) =
            self.apply_next_queued_session_history_traversal_request(webview_id)
        {
            completed_any = true;
            self.notify_embedder_of_completed_session_history_traversal_request(&traversal_request);
        }

        // Everything completed here finished without loading.
        // A traversal or document still in flight reports its own.
        if completed_any && !self.webview_is_navigating(webview_id) {
            self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStop);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#activate-history-entry>
    ///
    /// Activate the history entry indicated by the given [`NeedsToReload`]. Returns the
    /// [`PipelineId`] of the pipeline if the constellation is waiting for it to reload
    /// and `None` otherwise.
    #[servo_tracing::instrument(skip_all)]
    fn activate_history_entry_in_browsing_context(
        &mut self,
        browsing_context_id: BrowsingContextId,
        new_reloader: NeedsToReload,
    ) -> Option<PipelineId> {
        let new_pipeline_id = match new_reloader {
            NeedsToReload::No(pipeline_id) => pipeline_id,
            NeedsToReload::Yes(pipeline_id, mut load_data) => {
                debug!(
                    "{}: Reloading document {}",
                    browsing_context_id, pipeline_id,
                );

                // <https://html.spec.whatwg.org/multipage/#process-a-navigate-fetch>
                // Step 7. If entry's document state's reload pending is true, then set request's reload-navigation flag.
                // Step 8. Otherwise, if entry's document state's ever populated is true, then set request's history-navigation flag.
                load_data.history_navigation = true;
                load_data.reload_navigation = false;

                let (webview_id, old_pipeline_id, parent_pipeline_id, viewport_details, is_private) =
                    match self.browsing_contexts.get(&browsing_context_id) {
                        Some(ctx) => (
                            ctx.webview_id,
                            ctx.pipeline_id,
                            ctx.parent_pipeline_id,
                            ctx.viewport_details,
                            ctx.is_private,
                        ),
                        None => {
                            warn!("No browsing context to traverse!");
                            return None;
                        },
                    };
                let opener = match self.pipelines.get(&old_pipeline_id) {
                    Some(pipeline) => pipeline.opener,
                    None => None,
                };
                let new_pipeline_id = PipelineId::new();
                if parent_pipeline_id.is_none() {
                    // Report the navigation before creating the pipeline.
                    self.send_webdriver_load_status(
                        webview_id,
                        WebDriverLoadStatus::NavigationStart,
                    );
                }
                // Sanderling: without this the frame element never took notice of the page. It had no
                // `contentDocument` any more, and no `load` event.
                if let Some(parent_pipeline_id) = parent_pipeline_id {
                    let msg = ScriptThreadMessage::UpdatePipelineId(
                        parent_pipeline_id,
                        browsing_context_id,
                        webview_id,
                        new_pipeline_id,
                        UpdatePipelineIdReason::LoadingAgain,
                    );
                    let context = "Child loaded again after closure";
                    self.send_message_to_pipeline(parent_pipeline_id, msg, context);
                }
                self.new_pipeline(
                    new_pipeline_id,
                    browsing_context_id,
                    webview_id,
                    parent_pipeline_id,
                    opener,
                    viewport_details,
                    load_data.clone(),
                    is_private,
                    // TODO(jdm): We need to store the original target snapshot params
                    // with the pipeline when it's created, so we can support reloading
                    // a discarded document properly.
                    TargetSnapshotParams::default(),
                    None,
                );

                let webview = self
                    .webviews
                    .get_mut(&webview_id)
                    .expect("WebView for history traversal should always exist at this point");
                webview.add_pending_change(SessionHistoryChange {
                    webview_id,
                    browsing_context_id,
                    new_pipeline_id,
                    replace: Some(NeedsToReload::Yes(pipeline_id, load_data)),
                    // Browsing context must exist at this point.
                    new_browsing_context_info: None,
                    viewport_details,
                });
                return Some(new_pipeline_id);
            },
        };

        let (old_pipeline_id, parent_pipeline_id, webview_id) =
            match self.browsing_contexts.get_mut(&browsing_context_id) {
                Some(browsing_context) => {
                    let old_pipeline_id = browsing_context.pipeline_id;
                    browsing_context.update_current_entry(new_pipeline_id);
                    (
                        old_pipeline_id,
                        browsing_context.parent_pipeline_id,
                        browsing_context.webview_id,
                    )
                },
                None => {
                    warn!("{browsing_context_id}: Closed during traversal");
                    return None;
                },
            };

        self.notify_page_changed(webview_id, browsing_context_id);
        self.unload_document(old_pipeline_id);
        self.note_change_of_group(old_pipeline_id, new_pipeline_id);
        self.note_shown_to_debugger(browsing_context_id, new_pipeline_id);

        if let Some(new_pipeline) = self.pipelines.get_mut(&new_pipeline_id) {
            #[cfg(feature = "devtools")]
            if let Some(ref chan) = self.devtools_sender {
                let state = NavigationState::Start(new_pipeline.url.clone());
                let _ = chan.send(DevtoolsControlMsg::FromScript(
                    ScriptToDevtoolsControlMsg::Navigate(browsing_context_id, state),
                ));
                let page_info = DevtoolsPageInfo {
                    title: new_pipeline.title.clone(),
                    url: new_pipeline.url.clone(),
                    is_top_level_global: webview_id == browsing_context_id,
                    is_service_worker: false,
                };
                let state = NavigationState::Stop(new_pipeline.id, page_info);
                let _ = chan.send(DevtoolsControlMsg::FromScript(
                    ScriptToDevtoolsControlMsg::Navigate(browsing_context_id, state),
                ));
            }

            new_pipeline.set_has_active_document(true);

            // When navigating away from a Pipeline it is throttled, so if the WebView
            // is not hidden we must now unthrottle it.
            let webview_hidden = self
                .webviews
                .get(&webview_id)
                .is_none_or(|webview| webview.hidden());
            new_pipeline.send_throttle_messages(webview_hidden);

            self.notify_focus_state(new_pipeline_id);
            // The page before it has been left by now.
            self.with_service_workers(|workers, world| workers.pages_have_changed(world));
        }

        self.update_activity(old_pipeline_id);
        self.update_activity(new_pipeline_id);

        if let Some(parent_pipeline_id) = parent_pipeline_id {
            let msg = ScriptThreadMessage::UpdatePipelineId(
                parent_pipeline_id,
                browsing_context_id,
                webview_id,
                new_pipeline_id,
                UpdatePipelineIdReason::Traversal,
            );
            self.send_message_to_pipeline(parent_pipeline_id, msg, "Child traversed after closure");
        }

        None
    }

    #[servo_tracing::instrument(skip_all)]
    fn update_pipeline_history_state(
        &mut self,
        pipeline_id: PipelineId,
        history_state_id: Option<HistoryStateId>,
        url: ServoUrl,
    ) {
        if let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) {
            pipeline.history_state_id = history_state_id;
            pipeline.url = url.clone();
        }
        // Only for a page that is there: another one asks for its entries when it is shown.
        let entry_id = self.history_of_page(pipeline_id).and_then(|(context_id, history)| {
            history.place(context_id).map(|place| place.entry.id)
        });
        let msg =
            ScriptThreadMessage::UpdateHistoryState(pipeline_id, history_state_id, url, entry_id);
        self.send_message_to_pipeline(pipeline_id, msg, "History state updated after closure");
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_joint_session_history_length(
        &self,
        webview_id: WebViewId,
        response_sender: GenericSender<u32>,
    ) {
        let length = self
            .webviews
            .get(&webview_id)
            .map(|webview| webview.session_history.history_length())
            .unwrap_or(1);
        let _ = response_sender.send(length as u32);
    }

    /// Added for Sanderling: a new entry has cut off those that were ahead, also of other frames.
    fn tell_of_lost_entries(&mut self, webview_id: WebViewId) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        for browsing_context_id in webview.session_history.take_shortened() {
            let Some(context) = self.browsing_contexts.get(&browsing_context_id) else {
                continue;
            };
            let id = context.pipeline_id;
            let msg = ScriptThreadMessage::NavigationEntriesLost(id);
            self.send_message_to_pipeline(id, msg, "Lost entries after closure");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_push_history_state_msg(
        &mut self,
        pipeline_id: PipelineId,
        history_state_id: HistoryStateId,
        url: ServoUrl,
        entry_id: NavigationEntryId,
        navigation_state: NavigationState,
    ) {
        let place = self.place_of_page(pipeline_id);
        let (webview_id, browsing_context_id, old_state_id, old_url) = match self.pipelines.get_mut(&pipeline_id) {
            Some(pipeline) => {
                let old_history_state_id = pipeline.history_state_id;
                let old_url = replace(&mut pipeline.url, url.clone());
                pipeline.history_state_id = Some(history_state_id);
                (
                    pipeline.webview_id,
                    pipeline.browsing_context_id,
                    old_history_state_id,
                    old_url,
                )
            },
            None => {
                return warn!(
                    "{}: Push history state {} for closed pipeline",
                    pipeline_id, history_state_id,
                );
            },
        };

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return warn!("Ignoring history change in non-existent WebView ({webview_id:?}).");
        };
        let Some(mut place) = place else {
            return;
        };
        place.entry.id = entry_id;
        place.entry.url = url.clone();
        place.entry.state = navigation_state;
        // The page has left its initial entry, or what comes next would replace that.
        place.is_initial_about_blank = false;

        let diff = SessionHistoryDiff::Pipeline {
            browsing_context_id,
            pipeline_reloader: NeedsToReload::No(pipeline_id),
            new_history_state_id: history_state_id,
            new_url: url,
            old_history_state_id: old_state_id,
            old_url,
        };
        webview.session_history.push_diff(diff, place);
        self.tell_of_lost_entries(webview_id);
        self.notify_history_changed(webview_id);
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_replace_history_state_msg(
        &mut self,
        pipeline_id: PipelineId,
        history_state_id: HistoryStateId,
        url: ServoUrl,
        entry_id: NavigationEntryId,
        navigation_state: NavigationState,
    ) {
        let (webview_id, browsing_context_id) = match self.pipelines.get_mut(&pipeline_id) {
            Some(pipeline) => {
                pipeline.history_state_id = Some(history_state_id);
                pipeline.url = url.clone();
                (pipeline.webview_id, pipeline.browsing_context_id)
            },
            None => {
                return warn!(
                    "{}: Replace history state {} for closed pipeline",
                    history_state_id, pipeline_id
                );
            },
        };

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return warn!("Ignoring history change in non-existent WebView ({webview_id:?}).");
        };

        webview.session_history.replaced_place(
            browsing_context_id,
            NavigationEntry {
                id: entry_id,
                url: url.clone(),
                document: pipeline_id,
                state: navigation_state,
            },
        );
        webview
            .session_history
            .replace_history_state(pipeline_id, history_state_id, url);
        self.notify_history_changed(webview_id);
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_reload_msg(&mut self, webview_id: WebViewId) {
        let browsing_context_id = BrowsingContextId::from(webview_id);
        let pipeline_id = match self.browsing_contexts.get(&browsing_context_id) {
            Some(browsing_context) => browsing_context.pipeline_id,
            None => {
                return warn!("{}: Got reload event after closure", browsing_context_id);
            },
        };

        self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStart);
        if !self.send_message_to_pipeline(
            pipeline_id,
            ScriptThreadMessage::Reload(pipeline_id),
            "Got reload event after closure",
        ) {
            self.send_webdriver_load_status(webview_id, WebDriverLoadStatus::NavigationStop);
        }
    }

    /// Added for Sanderling: gives up the pages that have not come yet, and what is still missing
    /// of the one that is there. A page that is complete keeps its connections.
    fn handle_stop_loading_msg(&mut self, webview_id: WebViewId) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        for change in webview.remove_pending_changes_for_known_browsing_contexts() {
            self.close_pipeline(change.new_pipeline_id, DiscardBrowsingContext::No);
        }
        self.finish_completed_session_history_traversal_requests();
        // Nor does the page go where it has asked to go.
        if let Some(browsing_context) = self
            .browsing_contexts
            .get(&BrowsingContextId::from(webview_id))
        {
            self.pending_approval_navigations
                .remove(&browsing_context.pipeline_id);
        }

        let unfinished: Vec<_> = self
            .fully_active_browsing_contexts_iter(webview_id)
            .map(|browsing_context| browsing_context.pipeline_id)
            .filter(|pipeline_id| {
                (self.pipelines.get(pipeline_id)).is_some_and(|pipeline| !pipeline.load_finished)
            })
            .collect();
        for pipeline_id in unfinished {
            self.send_message_to_pipeline(
                pipeline_id,
                ScriptThreadMessage::StopLoading(pipeline_id),
                "Stopped after closure",
            );
        }

        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.send_screenshot_readiness_requests_to_pipelines(
                &self.browsing_contexts,
                &self.pipelines,
            );
        }
        // Here, so that it comes after what the closed pages have said.
        self.embedder_proxy
            .send(EmbedderMsg::NotifyLoadStatusChanged(
                webview_id,
                LoadStatus::Stopped,
            ));
    }

    /// <https://html.spec.whatwg.org/multipage/#window-post-message-steps>
    #[servo_tracing::instrument(skip_all)]
    fn handle_post_message_msg(
        &mut self,
        browsing_context_id: BrowsingContextId,
        source_pipeline: PipelineId,
        origin: Option<ImmutableOrigin>,
        source_origin: ImmutableOrigin,
        data: StructuredSerializedData,
    ) {
        let pipeline_id = match self.browsing_contexts.get(&browsing_context_id) {
            None => {
                return warn!(
                    "{}: PostMessage to closed browsing context",
                    browsing_context_id
                );
            },
            Some(browsing_context) => browsing_context.pipeline_id,
        };
        let source_webview = match self.pipelines.get(&source_pipeline) {
            Some(pipeline) => pipeline.webview_id,
            None => return warn!("{}: PostMessage from closed pipeline", source_pipeline),
        };

        let browsing_context_for_pipeline = |pipeline_id| {
            self.pipelines
                .get(&pipeline_id)
                .and_then(|pipeline| self.browsing_contexts.get(&pipeline.browsing_context_id))
        };
        let mut maybe_browsing_context = browsing_context_for_pipeline(source_pipeline);
        if maybe_browsing_context.is_none() {
            return warn!("{source_pipeline}: PostMessage from pipeline with closed parent");
        }

        // Step 8.3: Let source be the WindowProxy object corresponding to
        // incumbentSettings's global object (a Window object).
        // Note: done here to prevent a round-trip to the constellation later,
        // and to prevent panic as part of that round-trip
        // in the case that the source would already have been closed.
        let mut source_with_ancestry = vec![];
        while let Some(browsing_context) = maybe_browsing_context {
            source_with_ancestry.push(browsing_context.id);
            maybe_browsing_context = browsing_context
                .parent_pipeline_id
                .and_then(browsing_context_for_pipeline);
        }
        if let Some(target) = self.pipelines.get(&pipeline_id) {
            self.port_holders.give(&data, target.event_loop.id());
        }
        let msg = ScriptThreadMessage::PostMessage {
            target: pipeline_id,
            source_webview,
            source_with_ancestry,
            target_origin: origin,
            source_origin,
            data: Box::new(data),
        };
        self.send_message_to_pipeline(pipeline_id, msg, "PostMessage to closed pipeline");
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_focus_ancestor_browsing_contexts_for_focusing_steps(
        &mut self,
        pipeline_id: PipelineId,
        focused_child_browsing_context_id: Option<BrowsingContextId>,
        sequence: FocusSequenceNumber,
    ) {
        let browsing_context_id = match self.pipelines.get_mut(&pipeline_id) {
            Some(pipeline) => {
                pipeline.focus_sequence = sequence;
                pipeline.browsing_context_id
            },
            None => return warn!("{}: Focus parent after closure", pipeline_id),
        };

        // Ignore if the pipeline isn't fully active.
        if self.get_activity(pipeline_id) != DocumentActivity::FullyActive {
            debug!(
                "Ignoring the focus request because pipeline {} is not \
                fully active",
                pipeline_id
            );
            return;
        }

        // If a container with a non-null nested browsing context is focused,
        // the nested browsing context's active document becomes the focused
        // area of the top-level browsing context instead.
        let focused_browsing_context_id =
            focused_child_browsing_context_id.unwrap_or(browsing_context_id);

        // Send focus messages to the affected pipelines, except
        // `pipeline_id`, which has already its local focus state
        // updated.
        self.focus_browsing_context(Some(pipeline_id), focused_browsing_context_id);
    }

    /// Sanderling: gives the focus back to where it was before a frame took it that is not
    /// rendered. The frame does not hear of it: scripts that hold on to the focus, as those of
    /// dialogs do, would take it again at once, and so on without end.
    fn handle_refuse_focus_of_frame(
        &mut self,
        pipeline_id: PipelineId,
        refused: BrowsingContextId,
        keeps_focus: Option<BrowsingContextId>,
    ) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return warn!("{pipeline_id}: Refused the focus of a frame after closure");
        };
        let (webview_id, parent) = (pipeline.webview_id, pipeline.browsing_context_id);
        let Some(webview) = self.webviews.get(&webview_id) else {
            return warn!("{webview_id}: Refused the focus of a frame after closure");
        };
        // The focus may have moved on in the meantime.
        let focused = webview.focused_browsing_context_id;
        if !self.is_inclusive_descendant(focused, refused) {
            return;
        }
        let keeps_focus = keeps_focus.filter(|id| self.browsing_contexts.contains_key(id));
        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.focused_browsing_context_id = keeps_focus.unwrap_or(parent);
        }
        // That frame has been told that it lost the focus.
        if let Some(pipeline) = keeps_focus
            .and_then(|id| self.browsing_contexts.get(&id))
            .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id))
        {
            let pipeline_id = pipeline.id;
            let message = ScriptThreadMessage::FocusDocumentAsPartOfFocusingSteps(
                pipeline_id,
                pipeline.focus_sequence,
                None,
            );
            if let Err(error) = pipeline.event_loop.send(message) {
                self.handle_send_error(pipeline_id, error);
            }
        }
    }

    /// Sanderling: whether a browsing context is another one or somewhere inside it.
    fn is_inclusive_descendant(&self, id: BrowsingContextId, ancestor: BrowsingContextId) -> bool {
        self.ancestor_or_self_pipelines_of_browsing_context_iter(id)
            .any(|pipeline| pipeline.browsing_context_id == ancestor)
    }

    fn handle_focus_remote_browsing_context(
        &mut self,
        target: BrowsingContextId,
        operation: RemoteFocusOperation,
    ) {
        let Some(browsing_context) = self.browsing_contexts.get(&target) else {
            return warn!("{target:?} not found for focus message");
        };
        let pipeline_id = browsing_context.pipeline_id;
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return warn!("{pipeline_id:?} not found for focus message");
        };
        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::FocusDocument(pipeline_id, operation))
        {
            self.handle_send_error(pipeline_id, error);
        }
    }

    /// Perform [the focusing steps][1] for the active document of
    /// `focused_browsing_context_id`.
    ///
    /// If `initiator_pipeline_id` is specified, this method avoids sending
    /// a message to `initiator_pipeline_id`, assuming its local focus state has
    /// already been updated. This is necessary for performing the focusing
    /// steps for an object that is not the document itself but something that
    /// belongs to the document.
    ///
    /// [1]: https://html.spec.whatwg.org/multipage/#focusing-steps
    #[servo_tracing::instrument(skip_all)]
    fn focus_browsing_context(
        &mut self,
        initiator_pipeline_id: Option<PipelineId>,
        focused_browsing_context_id: BrowsingContextId,
    ) {
        let webview_id = match self.browsing_contexts.get(&focused_browsing_context_id) {
            Some(browsing_context) => browsing_context.webview_id,
            None => return warn!("Browsing context {} not found", focused_browsing_context_id),
        };

        // Update the webview’s focused browsing context.
        let old_focused_browsing_context_id = match self.webviews.get_mut(&webview_id) {
            Some(browser) => replace(
                &mut browser.focused_browsing_context_id,
                focused_browsing_context_id,
            ),
            None => {
                return warn!(
                    "{}: Browsing context for focus msg does not exist",
                    webview_id
                );
            },
        };

        // The following part is similar to [the focus update steps][1] except
        // that only `Document`s in the given focus chains are considered. It's
        // ultimately up to the script threads to fire focus events at the
        // affected objects.
        //
        // [1]: https://html.spec.whatwg.org/multipage/#focus-update-steps
        let mut old_focus_chain_pipelines: Vec<&Pipeline> = self
            .ancestor_or_self_pipelines_of_browsing_context_iter(old_focused_browsing_context_id)
            .collect();
        let mut new_focus_chain_pipelines: Vec<&Pipeline> = self
            .ancestor_or_self_pipelines_of_browsing_context_iter(focused_browsing_context_id)
            .collect();

        debug!(
            "old_focus_chain_pipelines = {:?}",
            old_focus_chain_pipelines
                .iter()
                .map(|p| p.id.to_string())
                .collect::<Vec<_>>()
        );
        debug!(
            "new_focus_chain_pipelines = {:?}",
            new_focus_chain_pipelines
                .iter()
                .map(|p| p.id.to_string())
                .collect::<Vec<_>>()
        );

        // At least the last entries should match. Otherwise something is wrong,
        // and we don't want to proceed and crash the top-level pipeline by
        // sending an impossible `Unfocus` message to it.
        match (
            &old_focus_chain_pipelines[..],
            &new_focus_chain_pipelines[..],
        ) {
            ([.., p1], [.., p2]) if p1.id == p2.id => {},
            _ => {
                warn!("Aborting the focus operation - focus chain sanity check failed");
                return;
            },
        }

        // > If the last entry in `old chain` and the last entry in `new chain`
        // > are the same, pop the last entry from `old chain` and the last
        // > entry from `new chain` and redo this step.
        let mut first_common_pipeline_in_chain = None;
        while let ([.., p1], [.., p2]) = (
            &old_focus_chain_pipelines[..],
            &new_focus_chain_pipelines[..],
        ) {
            if p1.id != p2.id {
                break;
            }
            old_focus_chain_pipelines.pop();
            first_common_pipeline_in_chain = new_focus_chain_pipelines.pop();
        }

        let mut send_errors = Vec::new();

        // > For each entry `entry` in `old chain`, in order, run these
        // > substeps: [...]
        for &pipeline in old_focus_chain_pipelines.iter() {
            if Some(pipeline.id) != initiator_pipeline_id {
                let msg = ScriptThreadMessage::UnfocusDocumentAsPartOfFocusingSteps(
                    pipeline.id,
                    pipeline.focus_sequence,
                );
                trace!("Sending {:?} to {}", msg, pipeline.id);
                if let Err(e) = pipeline.event_loop.send(msg) {
                    send_errors.push((pipeline.id, e));
                }
            } else {
                trace!(
                    "Not notifying {} - it's the initiator of this focus operation",
                    pipeline.id
                );
            }
        }

        // > For each entry entry in `new chain`, in reverse order, run these
        // > substeps: [...]
        // Changed for Sanderling: every document is told which of its own frames leads to the focus.
        // It was told of the frame that it is in itself, so that with a frame in a frame, the outer
        // documents took the focus off everything.
        for (index, &pipeline) in new_focus_chain_pipelines.iter().enumerate().rev() {
            let child_browsing_context_id = index
                .checked_sub(1)
                .map(|inner| new_focus_chain_pipelines[inner].browsing_context_id);
            // Don't send a message to the browsing context that initiated this
            // focus operation. It already knows that it has gotten focus.
            if Some(pipeline.id) != initiator_pipeline_id &&
                let Err(error) = pipeline.event_loop.send(
                    ScriptThreadMessage::FocusDocumentAsPartOfFocusingSteps(
                        pipeline.id,
                        pipeline.focus_sequence,
                        child_browsing_context_id,
                    ),
                )
            {
                send_errors.push((pipeline.id, error));
            }
        }
        let child_browsing_context_id = new_focus_chain_pipelines
            .last()
            .map(|pipeline| pipeline.browsing_context_id);

        if let Some(pipeline) = first_common_pipeline_in_chain &&
            Some(pipeline.id) != initiator_pipeline_id &&
            let Err(error) = pipeline.event_loop.send(
                ScriptThreadMessage::FocusDocumentAsPartOfFocusingSteps(
                    pipeline.id,
                    pipeline.focus_sequence,
                    child_browsing_context_id,
                ),
            )
        {
            send_errors.push((pipeline.id, error));
        }

        for (pipeline_id, error) in send_errors {
            self.handle_send_error(pipeline_id, error);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_remove_iframe_msg(
        &mut self,
        webview_id: WebViewId,
        browsing_context_id: BrowsingContextId,
    ) -> Vec<PipelineId> {
        let result = self
            .all_descendant_browsing_contexts_iter(browsing_context_id)
            .flat_map(|browsing_context| browsing_context.pipelines.iter().cloned())
            .collect();
        self.close_browsing_context(webview_id, browsing_context_id);
        result
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_create_canvas_paint_thread_msg(
        &mut self,
        process: Option<ScriptEventLoopId>,
        size: UntypedSize2D<u64>,
        response_sender: GenericSender<Option<(GenericSender<CanvasMsg>, CanvasId)>>,
    ) {
        let owner = match process {
            Some(event_loop) => {
                let Some(paint_api) = self.painters_of_processes.get(&event_loop).cloned() else {
                    warn!("A canvas for a process that is gone");
                    let _ = response_sender.send(None);
                    return;
                };
                Some(CanvasOwner { event_loop, paint_api })
            },
            None => None,
        };
        let (canvas_data_sender, canvas_data_receiver) = unbounded();
        let canvas_sender = self.canvas.get_or_init(|| self.create_canvas_paint_thread());

        let response = if let Err(e) = canvas_sender.send(ConstellationCanvasMsg::Create {
            sender: canvas_data_sender,
            size,
            owner,
        }) {
            warn!("Create canvas paint thread failed ({})", e);
            None
        } else {
            match canvas_data_receiver.recv() {
                Ok(canvas) => canvas,
                Err(e) => {
                    warn!("Create canvas paint thread id response failed ({})", e);
                    None
                },
            }
        };
        if let Err(e) = response_sender.send(response) {
            warn!("Create canvas paint thread response failed ({})", e);
        }
    }

    /// Report a navigation status to the WebDriver server for `webview_id`, if registered.
    fn send_webdriver_load_status(&mut self, webview_id: WebViewId, status: WebDriverLoadStatus) {
        match status {
            WebDriverLoadStatus::NavigationStart => {
                self.webdriver_navigating_webviews.insert(webview_id);
            },
            _ => {
                self.webdriver_navigating_webviews.remove(&webview_id);
            },
        }

        let Some(sender) = self.webdriver_load_status_senders.get(&webview_id) else {
            return;
        };
        let _ = sender.send(WebDriverLoadStatusMessage { webview_id, status });
    }

    /// Dispatch a script command to the current pipeline of the browsing context.
    fn dispatch_webdriver_script_command(
        &mut self,
        browsing_context_id: BrowsingContextId,
        cmd: WebDriverScriptCommand,
    ) {
        let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) else {
            return warn!("{}: Browsing context is not ready", browsing_context_id);
        };
        let pipeline_id = browsing_context.pipeline_id;
        let control_msg = ScriptThreadMessage::WebDriverScriptCommand(pipeline_id, cmd);
        self.send_message_to_pipeline(pipeline_id, control_msg, "ScriptCommand after closure");
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_webdriver_msg(&mut self, msg: WebDriverCommandMsg) {
        // Find the script channel for the given parent pipeline,
        // and pass the event to that script thread.
        match msg {
            WebDriverCommandMsg::IsBrowsingContextOpen(browsing_context_id, response_sender) => {
                let is_open = self.browsing_contexts.contains_key(&browsing_context_id);
                let _ = response_sender.send(is_open);
            },
            WebDriverCommandMsg::FocusBrowsingContext(browsing_context_id) => {
                self.handle_focus_remote_browsing_context(
                    browsing_context_id,
                    RemoteFocusOperation::Viewport,
                );
            },
            WebDriverCommandMsg::AddLoadStatusSender(webview_id, sender) => {
                self.webdriver_load_status_senders
                    .insert(webview_id, sender);
            },
            WebDriverCommandMsg::RemoveLoadStatusSender(webview_id) => {
                self.webdriver_load_status_senders.remove(&webview_id);
            },
            WebDriverCommandMsg::IsNavigationInProgress(webview_id, response_sender) => {
                let in_progress = self.webdriver_navigating_webviews.contains(&webview_id);
                let _ = response_sender.send(in_progress);
            },
            // TODO: This should use the ScriptThreadMessage::EvaluateJavaScript command
            WebDriverCommandMsg::ScriptCommand(browsing_context_id, cmd) => {
                self.dispatch_webdriver_script_command(browsing_context_id, cmd);
            },
            WebDriverCommandMsg::CloseWebView(..) |
            WebDriverCommandMsg::NewWindow(..) |
            WebDriverCommandMsg::SelectWebViewForInteraction(..) |
            WebDriverCommandMsg::IsWebViewOpen(..) |
            WebDriverCommandMsg::GetWindowRect(..) |
            WebDriverCommandMsg::GetViewportSize(..) |
            WebDriverCommandMsg::SetWindowRect(..) |
            WebDriverCommandMsg::MaximizeWebView(..) |
            WebDriverCommandMsg::LoadUrl(..) |
            WebDriverCommandMsg::Refresh(..) |
            WebDriverCommandMsg::InputEvent(..) |
            WebDriverCommandMsg::TakeScreenshot(..) => {
                unreachable!("This command should be send directly to the embedder.");
            },
            _ => {
                warn!("Unhandled WebDriver command: {:?}", msg);
            },
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn set_webview_hidden(&mut self, webview_id: WebViewId, hidden: bool) {
        if self
            .webviews
            .get_mut(&webview_id)
            .is_none_or(|webview| !webview.set_hidden(hidden))
        {
            return;
        }

        for pipeline in self.pipelines.values() {
            if pipeline.webview_id == webview_id {
                pipeline.send_throttle_messages(hidden);
                pipeline.send_hidden_message(hidden);
            }
        }
        if hidden {
            self.trim_history(webview_id);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn notify_history_changed(&self, webview_id: WebViewId) {
        // Send a flat projection of the history to embedder.
        // The final vector is a concatenation of the URLs of the past
        // entries, the current entry and the future entries.
        // URLs of inner frames are ignored and replaced with the URL
        // of the parent.

        let session_history = match self.webviews.get(&webview_id) {
            Some(webview) => &webview.session_history,
            None => {
                return warn!(
                    "{}: Session history does not exist for browsing context",
                    webview_id
                );
            },
        };

        let browsing_context_id = BrowsingContextId::from(webview_id);
        let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) else {
            return warn!("notify_history_changed error after top-level browsing context closed.");
        };

        let current_url = match self.pipelines.get(&browsing_context.pipeline_id) {
            Some(pipeline) => pipeline.url.clone(),
            None => {
                return warn!("{}: Refresh after closure", browsing_context.pipeline_id);
            },
        };

        // If URL was ignored, use the URL of the previous SessionHistoryEntry, which
        // is the URL of the parent browsing context.
        let resolve_url_future =
            |previous_url: &mut ServoUrl, diff: &SessionHistoryDiff| match *diff {
                SessionHistoryDiff::BrowsingContext {
                    browsing_context_id,
                    ref new_reloader,
                    ..
                } => {
                    if browsing_context_id == webview_id {
                        let url = match *new_reloader {
                            NeedsToReload::No(pipeline_id) => {
                                match self.pipelines.get(&pipeline_id) {
                                    Some(pipeline) => pipeline.url.clone(),
                                    None => previous_url.clone(),
                                }
                            },
                            NeedsToReload::Yes(_, ref load_data) => load_data.url.clone(),
                        };
                        *previous_url = url.clone();
                        Some(url)
                    } else {
                        Some(previous_url.clone())
                    }
                },
                SessionHistoryDiff::Pipeline {
                    browsing_context_id,
                    ref new_url,
                    ..
                } => {
                    if browsing_context_id == webview_id {
                        *previous_url = new_url.clone();
                    }
                    Some(previous_url.clone())
                },
            };

        let resolve_url_past = |previous_url: &mut ServoUrl, diff: &SessionHistoryDiff| match *diff
        {
            SessionHistoryDiff::BrowsingContext {
                browsing_context_id,
                ref old_reloader,
                ..
            } => {
                if browsing_context_id == webview_id {
                    let url = match *old_reloader {
                        NeedsToReload::No(pipeline_id) => match self.pipelines.get(&pipeline_id) {
                            Some(pipeline) => pipeline.url.clone(),
                            None => previous_url.clone(),
                        },
                        NeedsToReload::Yes(_, ref load_data) => load_data.url.clone(),
                    };
                    *previous_url = url.clone();
                    Some(url)
                } else {
                    Some(previous_url.clone())
                }
            },
            SessionHistoryDiff::Pipeline {
                browsing_context_id,
                ref old_url,
                ..
            } => {
                if browsing_context_id == webview_id {
                    *previous_url = old_url.clone();
                }
                Some(previous_url.clone())
            },
        };

        let mut entries: Vec<ServoUrl> = session_history
            .past
            .iter()
            .rev()
            .scan(current_url.clone(), &resolve_url_past)
            .collect();

        entries.reverse();

        let current_index = entries.len();

        entries.push(current_url.clone());

        entries.extend(
            session_history
                .future
                .iter()
                .rev()
                .scan(current_url, &resolve_url_future),
        );
        self.constellation_to_embedder_proxy
            .send(ConstellationToEmbedderMsg::HistoryChanged(
                webview_id,
                browsing_context.pipeline_id,
                entries,
                current_index,
            ));
    }

    #[servo_tracing::instrument(skip_all)]
    fn change_session_history(&mut self, change: SessionHistoryChange) {
        debug!(
            "{}: Setting to {}",
            change.browsing_context_id, change.new_pipeline_id
        );

        // If the currently focused browsing context is a child of the browsing
        // context in which the page is being loaded, then update the focused
        // browsing context to be the one where the page is being loaded.
        if self.focused_browsing_context_is_descendant_of(&change) &&
            let Some(webview) = self.webviews.get_mut(&change.webview_id)
        {
            webview.focused_browsing_context_id = change.browsing_context_id;
        }

        let (old_pipeline_id, webview_id) =
            match self.browsing_contexts.get_mut(&change.browsing_context_id) {
                Some(browsing_context) => {
                    debug!("Adding pipeline to existing browsing context.");
                    let old_pipeline_id = browsing_context.pipeline_id;
                    browsing_context.pipelines.insert(change.new_pipeline_id);
                    browsing_context.update_current_entry(change.new_pipeline_id);
                    (Some(old_pipeline_id), Some(browsing_context.webview_id))
                },
                None => {
                    debug!("Adding pipeline to new browsing context.");
                    (None, None)
                },
            };

        if let Some(old_pipeline_id) = old_pipeline_id {
            self.notify_page_changed(change.webview_id, change.browsing_context_id);
            self.unload_document(old_pipeline_id);
            self.note_change_of_group(old_pipeline_id, change.new_pipeline_id);
        }
        self.note_shown_to_debugger(change.browsing_context_id, change.new_pipeline_id);

        // Added for Sanderling: the entries for the Navigation API.
        let place = self.place_of_page(change.new_pipeline_id);
        let is_reload = self
            .pipelines
            .get(&change.new_pipeline_id)
            .is_some_and(|pipeline| pipeline.load_data.reload_navigation);
        let Some(webview) = self.webviews.get_mut(&change.webview_id) else {
            return warn!("Ignoring history change in non-existent WebView ({webview_id:?}).");
        };
        let from = webview.session_history.place(change.browsing_context_id);
        let kind = match &change.replace {
            Some(NeedsToReload::Yes(..)) => NavigationKind::Traverse,
            Some(NeedsToReload::No(..)) if is_reload => NavigationKind::Reload,
            Some(NeedsToReload::No(..)) => NavigationKind::Replace,
            None => NavigationKind::Push,
        };
        let context_id = change.browsing_context_id;
        if (change.replace.is_some() || old_pipeline_id.is_none()) &&
            let Some(place) = &place
        {
            webview
                .session_history
                .opened_page(context_id, place.clone(), from.clone(), kind);
        }

        match old_pipeline_id {
            None => {
                let Some(new_context_info) = change.new_browsing_context_info else {
                    return warn!(
                        "{}: No NewBrowsingContextInfo for browsing context",
                        change.browsing_context_id,
                    );
                };
                self.new_browsing_context(
                    change.browsing_context_id,
                    change.webview_id,
                    change.new_pipeline_id,
                    new_context_info.parent_pipeline_id,
                    change.viewport_details,
                    new_context_info.is_private,
                    new_context_info.inherited_secure_context,
                    new_context_info.upgrade_insecure_navigations_set,
                );
                self.update_activity(change.new_pipeline_id);
            },
            Some(old_pipeline_id) => {
                // Deactivate the old pipeline, and activate the new one.
                let (pipelines_to_close, states_to_close) = if let Some(replace_reloader) =
                    change.replace
                {
                    webview.session_history.replace_reloader(
                        replace_reloader.clone(),
                        NeedsToReload::No(change.new_pipeline_id),
                    );

                    match replace_reloader {
                        NeedsToReload::No(pipeline_id) => (Some(vec![pipeline_id]), None),
                        NeedsToReload::Yes(..) => (None, None),
                    }
                } else {
                    let diff = SessionHistoryDiff::BrowsingContext {
                        browsing_context_id: change.browsing_context_id,
                        new_reloader: NeedsToReload::No(change.new_pipeline_id),
                        old_reloader: NeedsToReload::No(old_pipeline_id),
                    };

                    let mut pipelines_to_close = vec![];
                    let mut states_to_close = FxHashMap::default();

                    let Some(place) = place else {
                        return warn!("{}: Opened after closure", change.new_pipeline_id);
                    };
                    let diffs_to_close = webview.session_history.push_diff(diff, place.clone());
                    webview
                        .session_history
                        .opened_page(context_id, place, from, kind);
                    for diff in diffs_to_close {
                        match diff {
                            SessionHistoryDiff::BrowsingContext { new_reloader, .. } => {
                                if let Some(pipeline_id) = new_reloader.alive_pipeline_id() {
                                    pipelines_to_close.push(pipeline_id);
                                }
                            },
                            SessionHistoryDiff::Pipeline {
                                pipeline_reloader,
                                new_history_state_id,
                                ..
                            } => {
                                if let Some(pipeline_id) = pipeline_reloader.alive_pipeline_id() {
                                    let states =
                                        states_to_close.entry(pipeline_id).or_insert(Vec::new());
                                    states.push(new_history_state_id);
                                }
                            },
                        }
                    }

                    (Some(pipelines_to_close), Some(states_to_close))
                };

                self.update_activity(old_pipeline_id);
                self.update_activity(change.new_pipeline_id);

                if let Some(states_to_close) = states_to_close {
                    for (pipeline_id, states) in states_to_close {
                        let msg = ScriptThreadMessage::RemoveHistoryStates(pipeline_id, states);
                        if !self.send_message_to_pipeline(
                            pipeline_id,
                            msg,
                            "Removed history states after closure",
                        ) {
                            return;
                        }
                    }
                }

                if let Some(pipelines_to_close) = pipelines_to_close {
                    for pipeline_id in pipelines_to_close {
                        self.close_pipeline(pipeline_id, DiscardBrowsingContext::No);
                    }
                }
            },
        }

        if let Some(webview_id) = webview_id {
            self.trim_history(webview_id);
        }

        self.notify_focus_state(change.new_pipeline_id);

        self.tell_of_lost_entries(change.webview_id);
        self.notify_history_changed(change.webview_id);
        self.set_frame_tree_for_webview(change.webview_id);
        // The page before it has been left by now.
        self.with_service_workers(|workers, world| workers.pages_have_changed(world));
    }

    /// Update the focus state of the specified pipeline that recently became
    /// active (thus doesn't have a focused container element) and may have
    /// out-dated information.
    fn notify_focus_state(&mut self, pipeline_id: PipelineId) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return warn!("Pipeline {pipeline_id} is closed");
        };

        let is_focused = match self.webviews.get(&pipeline.webview_id) {
            Some(webview) => webview.focused_browsing_context_id == pipeline.browsing_context_id,
            None => {
                return warn!(
                    "Pipeline {pipeline_id}'s top-level browsing context {} is closed",
                    pipeline.webview_id
                );
            },
        };

        // If the browsing context is focused, focus the document
        let msg = if is_focused {
            ScriptThreadMessage::FocusDocumentAsPartOfFocusingSteps(
                pipeline_id,
                pipeline.focus_sequence,
                None,
            )
        } else {
            ScriptThreadMessage::UnfocusDocumentAsPartOfFocusingSteps(
                pipeline_id,
                pipeline.focus_sequence,
            )
        };
        if let Err(e) = pipeline.event_loop.send(msg) {
            self.handle_send_error(pipeline_id, e);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn focused_browsing_context_is_descendant_of(&self, change: &SessionHistoryChange) -> bool {
        let focused_browsing_context_id = self
            .webviews
            .get(&change.webview_id)
            .map(|webview| webview.focused_browsing_context_id);
        focused_browsing_context_id.is_some_and(|focused_browsing_context_id| {
            focused_browsing_context_id == change.browsing_context_id ||
                self.fully_active_descendant_browsing_contexts_iter(change.browsing_context_id)
                    .any(|nested_ctx| nested_ctx.id == focused_browsing_context_id)
        })
    }

    /// Changed for Sanderling: whether the embedder has put this page to sleep, which it does by
    /// loading [`SLEEPING_PAGE`].
    fn is_asleep(&self, webview_id: WebViewId) -> bool {
        self.browsing_contexts
            .get(&BrowsingContextId::from(webview_id))
            .and_then(|browsing_context| self.pipelines.get(&browsing_context.pipeline_id))
            .is_some_and(|pipeline| pipeline.url.as_str() == SLEEPING_PAGE)
    }

    #[servo_tracing::instrument(skip_all)]
    fn trim_history(&mut self, webview_id: WebViewId) {
        let pipelines_to_evict = {
            let Some(webview) = self.webviews.get(&webview_id) else {
                return warn!("Not trimming history for non-existent WebView ({webview_id:}");
            };
            // Changed for Sanderling: keep less for a page that nobody looks at, and nothing for
            // one that sleeps.
            let history_length = pref!(session_history_max_length) as usize;
            let history_length = if self.is_asleep(webview_id) {
                0
            } else if webview.hidden() {
                history_length.min(1)
            } else {
                history_length
            };

            // Changed for Sanderling: only whole pages count. The frames of a page can go to many
            // places while it loads, and closing each would slow it down.
            let page_id = BrowsingContextId::from(webview_id);
            let too_far = || {
                let mut pages = 0;
                move |(index, diff): &(usize, &SessionHistoryDiff)| {
                    let is_too_far = pages >= history_length || *index >= MAX_ALIVE_ENTRIES;
                    if let SessionHistoryDiff::BrowsingContext {
                        browsing_context_id,
                        ..
                    } = diff &&
                        *browsing_context_id == page_id
                    {
                        pages += 1;
                    }
                    is_too_far
                }
            };

            // Both the past and the future are stored with the nearest entries at the end.
            let past_trim = webview
                .session_history
                .past
                .iter()
                .rev()
                .enumerate()
                .filter(too_far())
                .filter_map(|(_, diff)| diff.alive_old_pipeline());
            let future_trim = webview
                .session_history
                .future
                .iter()
                .rev()
                .enumerate()
                .filter(too_far())
                .filter_map(|(_, diff)| diff.alive_new_pipeline());

            past_trim.chain(future_trim).collect::<Vec<_>>()
        };
        self.evict(webview_id, pipelines_to_evict);
    }

    /// Added for Sanderling: lets go of the pages that were left as long ago as
    /// `keep_left_pages_for`. The history then has only their addresses and how far they were
    /// scrolled. A page stays if the user would lose what they have typed there.
    #[servo_tracing::instrument(skip_all)]
    fn let_go_of_left_pages(&mut self) {
        self.look_for_left_pages_at = None;
        let Some(keep_for) = self.keep_left_pages_for else {
            return;
        };
        let now = Instant::now();
        let mut next = None;
        let mut due = vec![];
        for (webview_id, webview) in &self.webviews {
            let page_id = BrowsingContextId::from(*webview_id);
            let history = &webview.session_history;
            let past = (history.past.iter()).filter_map(|diff| diff.alive_old_pipeline());
            let future = (history.future.iter()).filter_map(|diff| diff.alive_new_pipeline());
            let mut left = vec![];
            for pipeline_id in past.chain(future) {
                let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
                    continue;
                };
                let (Some(left_at), true) = (
                    pipeline.left_at,
                    // Only whole pages, as in `trim_history`.
                    pipeline.browsing_context_id == page_id &&
                        // Others cannot be loaded again, or not without sending a form again.
                        matches!(pipeline.url.scheme(), "http" | "https") &&
                        pipeline.load_data.method.as_str() == "GET" &&
                        !self.has_edits(pipeline),
                ) else {
                    continue;
                };
                let due_at = left_at + keep_for;
                if due_at > now {
                    next = Some(next.map_or(due_at, |next: Instant| next.min(due_at)));
                } else if !left.contains(&pipeline_id) {
                    left.push(pipeline_id);
                }
            }
            if !left.is_empty() {
                due.push((*webview_id, left));
            }
        }
        self.look_for_left_pages_at = next;
        for (webview_id, left) in due {
            self.evict(webview_id, left);
            self.constellation_to_embedder_proxy
                .send(ConstellationToEmbedderMsg::LeftPagesGone(webview_id));
        }
    }

    /// Added for Sanderling: whether the user has typed or chosen something in this page or in one
    /// of its frames.
    fn has_edits(&self, page: &Pipeline) -> bool {
        page.is_edited ||
            page.children
                .iter()
                .flat_map(|child| self.all_descendant_browsing_contexts_iter(*child))
                .flat_map(|frame| &frame.pipelines)
                .filter_map(|id| self.pipelines.get(id))
                .any(|pipeline| pipeline.is_edited)
    }

    /// Closes pages of the history, which are loaded again when the user goes back to them.
    fn evict(&mut self, webview_id: WebViewId, pipelines_to_evict: Vec<PipelineId>) {
        let mut dead_pipelines = vec![];
        for evicted_id in pipelines_to_evict {
            let Some(load_data) = self.refresh_load_data(evicted_id) else {
                continue;
            };
            // Changed for Sanderling: loading this again would send the form again.
            if load_data.method.as_str() != "GET" {
                continue;
            }

            dead_pipelines.push((evicted_id, NeedsToReload::Yes(evicted_id, load_data)));
            self.close_pipeline(evicted_id, DiscardBrowsingContext::No);
        }

        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            for (alive_id, dead) in dead_pipelines {
                webview
                    .session_history
                    .replace_reloader(NeedsToReload::No(alive_id), dead);
            }
        };
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_activate_document_msg(&mut self, webview_id: WebViewId, pipeline_id: PipelineId) {
        debug!("{}: Document ready to activate", pipeline_id);

        // Find the pending change whose new pipeline id is pipeline_id. If it is found, remove
        // it from the pending changes, and make it the active document of its frame.
        let Some(change) = self
            .webviews
            .get_mut(&webview_id)
            .and_then(|webview| webview.remove_pending_change_for_pipeline(pipeline_id))
        else {
            return;
        };

        // Notify the parent (if there is one).
        let parent_pipeline_id = match change.new_browsing_context_info {
            // This will be a new browsing context.
            Some(ref info) => info.parent_pipeline_id,
            // This is an existing browsing context.
            None => match self.browsing_contexts.get(&change.browsing_context_id) {
                Some(ctx) => ctx.parent_pipeline_id,
                None => {
                    return warn!(
                        "{}: Activated document after closure of {}",
                        change.new_pipeline_id, change.browsing_context_id,
                    );
                },
            },
        };
        if let Some(parent_pipeline_id) = parent_pipeline_id &&
            let Some(parent_pipeline) = self.pipelines.get(&parent_pipeline_id)
        {
            let msg = ScriptThreadMessage::UpdatePipelineId(
                parent_pipeline_id,
                change.browsing_context_id,
                webview_id,
                pipeline_id,
                UpdatePipelineIdReason::Navigation,
            );
            let _ = parent_pipeline.event_loop.send(msg);
        }

        self.change_session_history(change);

        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.send_screenshot_readiness_requests_to_pipelines(
                &self.browsing_contexts,
                &self.pipelines,
            );
        }
    }

    /// Called when the window is resized.
    #[servo_tracing::instrument(skip_all)]
    fn handle_change_viewport_details_msg(
        &mut self,
        webview_id: WebViewId,
        new_viewport_details: ViewportDetails,
        size_type: WindowSizeType,
    ) {
        debug!(
            "handle_change_viewport_details_msg: {:?}",
            new_viewport_details
        );

        let browsing_context_id = BrowsingContextId::from(webview_id);
        self.resize_browsing_context(
            webview_id,
            new_viewport_details,
            size_type,
            browsing_context_id,
        );
    }

    /// Called when the window exits from fullscreen mode
    #[servo_tracing::instrument(skip_all)]
    fn handle_exit_fullscreen_msg(&mut self, webview_id: WebViewId) {
        let browsing_context_id = BrowsingContextId::from(webview_id);
        self.switch_fullscreen_mode(browsing_context_id);
    }

    /// Get the current activity of a pipeline.
    #[servo_tracing::instrument(skip_all)]
    fn get_activity(&self, pipeline_id: PipelineId) -> DocumentActivity {
        let mut ancestor_id = pipeline_id;
        loop {
            if let Some(ancestor) = self.pipelines.get(&ancestor_id) &&
                let Some(browsing_context) =
                    self.browsing_contexts.get(&ancestor.browsing_context_id) &&
                browsing_context.pipeline_id == ancestor_id
            {
                if let Some(parent_pipeline_id) = browsing_context.parent_pipeline_id {
                    ancestor_id = parent_pipeline_id;
                    continue;
                } else if self
                    .webviews
                    .get(&ancestor.webview_id)
                    .is_some_and(|webview| webview.is_left)
                {
                    // Added for Sanderling.
                    return match pipeline_id == ancestor_id {
                        true => DocumentActivity::Inactive,
                        false => DocumentActivity::Active,
                    };
                } else {
                    return DocumentActivity::FullyActive;
                }
            }
            if pipeline_id == ancestor_id {
                return DocumentActivity::Inactive;
            } else {
                return DocumentActivity::Active;
            }
        }
    }

    /// Set the current activity of a pipeline.
    #[servo_tracing::instrument(skip_all)]
    fn set_activity(&self, pipeline_id: PipelineId, activity: DocumentActivity) {
        debug!("{}: Setting activity to {:?}", pipeline_id, activity);
        if let Some(pipeline) = self.pipelines.get(&pipeline_id) {
            pipeline.set_activity(activity);
            let child_activity = if activity == DocumentActivity::Inactive {
                DocumentActivity::Active
            } else {
                activity
            };
            for child_id in &pipeline.children {
                if let Some(child) = self.browsing_contexts.get(child_id) {
                    self.set_activity(child.pipeline_id, child_activity);
                }
            }
        }
    }

    /// Update the current activity of a pipeline.
    #[servo_tracing::instrument(skip_all)]
    fn update_activity(&self, pipeline_id: PipelineId) {
        self.set_activity(pipeline_id, self.get_activity(pipeline_id));
    }

    /// Handle updating the size of a browsing context.
    /// This notifies every pipeline in the context of the new size.
    #[servo_tracing::instrument(skip_all)]
    fn resize_browsing_context(
        &mut self,
        webview_id: WebViewId,
        new_viewport_details: ViewportDetails,
        size_type: WindowSizeType,
        browsing_context_id: BrowsingContextId,
    ) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            warn!("Resizing browsing context for unkown WebView: {webview_id:?}");
            return;
        };

        if let Some(browsing_context) = self.browsing_contexts.get_mut(&browsing_context_id) {
            browsing_context.viewport_details = new_viewport_details;
            // Send Resize (or ResizeInactive) messages to each pipeline in the frame tree.
            let pipeline_id = browsing_context.pipeline_id;
            let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
                return warn!("{}: Resized after closing", pipeline_id);
            };
            let _ = pipeline.event_loop.send(ScriptThreadMessage::Resize(
                pipeline.id,
                new_viewport_details,
                size_type,
            ));
            let pipeline_ids = browsing_context
                .pipelines
                .iter()
                .filter(|pipeline_id| **pipeline_id != pipeline.id);
            for id in pipeline_ids {
                if let Some(pipeline) = self.pipelines.get(id) {
                    let _ = pipeline
                        .event_loop
                        .send(ScriptThreadMessage::ResizeInactive(
                            pipeline.id,
                            new_viewport_details,
                        ));
                }
            }
        } else {
            webview.add_viewport_details(browsing_context_id, new_viewport_details);
        }

        // Send resize message to any pending pipelines that aren't loaded yet.
        for change in &webview.pending_changes {
            let pipeline_id = change.new_pipeline_id;
            let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
                warn!("Pending pipeline is closed: {pipeline_id}");
                continue;
            };
            if pipeline.browsing_context_id == browsing_context_id {
                let _ = pipeline.event_loop.send(ScriptThreadMessage::Resize(
                    pipeline.id,
                    new_viewport_details,
                    size_type,
                ));
            }
        }
    }

    /// Handle theme change events from the embedder and forward them to all appropriate `ScriptThread`s.
    #[servo_tracing::instrument(skip_all)]
    fn handle_theme_change(&mut self, webview_id: WebViewId, theme: Theme) {
        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            warn!("Received theme change request for unknown WebViewId: {webview_id:?}");
            return;
        };
        if !webview.set_theme(theme) {
            return;
        }
        let state = webview.state();
        for event_loop in self.event_loops() {
            if let Err(error) =
                event_loop.send(ScriptThreadMessage::UpdateWebViewState(state.clone()))
            {
                warn!(
                    "Sending to closed event loop ({:?}): {error}",
                    event_loop.id()
                );
            }
        }
    }

    // Handle switching from fullscreen mode
    #[servo_tracing::instrument(skip_all)]
    fn switch_fullscreen_mode(&mut self, browsing_context_id: BrowsingContextId) {
        if let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) {
            let pipeline_id = browsing_context.pipeline_id;
            let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
                return warn!("{pipeline_id}: Switched from fullscreen mode after closing",);
            };
            let _ = pipeline
                .event_loop
                .send(ScriptThreadMessage::ExitFullScreen(pipeline.id));
        }
    }

    // Close and return the browsing context with the given id (and its children), if it exists.
    #[servo_tracing::instrument(skip_all)]
    fn close_browsing_context(
        &mut self,
        webview_id: WebViewId,
        browsing_context_id: BrowsingContextId,
    ) -> Option<BrowsingContext> {
        debug!("{}: Closing", browsing_context_id);

        self.close_browsing_context_children(
            webview_id,
            browsing_context_id,
            DiscardBrowsingContext::Yes,
        );

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            warn!("Closing BrowsingContext in unknown WebView: {webview_id:?}");
            return self.browsing_contexts.remove(&browsing_context_id);
        };

        webview.close_browsing_context(browsing_context_id);

        let Some(browsing_context) = self.browsing_contexts.remove(&browsing_context_id) else {
            warn!("fn close_browsing_context: {browsing_context_id}: Closing twice");
            return None;
        };

        if let Some(parent_pipeline_id) = browsing_context.parent_pipeline_id {
            match self.pipelines.get_mut(&parent_pipeline_id) {
                None => {
                    warn!("{parent_pipeline_id}: Child closed after parent");
                },
                Some(parent_pipeline) => {
                    parent_pipeline.remove_child(browsing_context_id);

                    // If `browsing_context_id` has focus, focus the parent browsing context
                    if webview.focused_browsing_context_id == browsing_context_id {
                        trace!(
                            "About-to-be-closed browsing context {} is currently focused, so \
                                focusing its parent {}",
                            browsing_context_id, parent_pipeline.browsing_context_id
                        );
                        webview.focused_browsing_context_id = parent_pipeline.browsing_context_id;
                    }
                },
            };
        }

        debug!("{}: Closed", browsing_context_id);
        Some(browsing_context)
    }

    // Close the children of a browsing context
    #[servo_tracing::instrument(skip_all)]
    fn close_browsing_context_children(
        &mut self,
        webview_id: WebViewId,
        browsing_context_id: BrowsingContextId,
        dbc: DiscardBrowsingContext,
    ) {
        debug!("{}: Closing browsing context children", browsing_context_id);

        // Store information about the pipelines to be closed. Then close the
        // pipelines, before removing ourself from the browsing_contexts hash map. This
        // ordering is vital - so that if close_pipeline() ends up closing
        // any child browsing contexts, they can be removed from the parent browsing context correctly.
        let mut pipelines_to_close: Vec<_> = {
            let Some(webview) = self.webviews.get(&webview_id) else {
                return warn!(
                    "Couldnot find WebView for closing browsing context id: {webview_id:?}"
                );
            };
            webview
                .pending_changes
                .iter()
                .filter(|change| change.browsing_context_id == browsing_context_id)
                .map(|change| change.new_pipeline_id)
                .collect()
        };

        if let Some(browsing_context) = self.browsing_contexts.get(&browsing_context_id) {
            pipelines_to_close.extend(&browsing_context.pipelines)
        }

        for pipeline_id in pipelines_to_close {
            self.close_pipeline(pipeline_id, dbc);
        }

        debug!("{}: Closed browsing context children", browsing_context_id);
    }

    /// Returns the [LoadData] associated with the given pipeline if it exists,
    /// containing the most recent URL associated with the given pipeline.
    fn refresh_load_data(&self, pipeline_id: PipelineId) -> Option<LoadData> {
        self.pipelines.get(&pipeline_id).map(|pipeline| {
            let mut load_data = pipeline.load_data.clone();
            load_data.url = pipeline.url.clone();
            load_data
        })
    }

    // Discard the pipeline for a given document, udpdate the joint session history.
    #[servo_tracing::instrument(skip_all)]
    fn handle_discard_document(&mut self, webview_id: WebViewId, pipeline_id: PipelineId) {
        // Added for Sanderling: the webview has nothing without this page.
        if self
            .webviews
            .get(&webview_id)
            .is_some_and(|webview| webview.is_left) &&
            self.browsing_contexts
                .get(&BrowsingContextId::from(webview_id))
                .is_some_and(|context| context.pipeline_id == pipeline_id)
        {
            self.constellation_to_embedder_proxy
                .send(ConstellationToEmbedderMsg::LeftPagesGone(webview_id));
            return;
        }
        let Some(load_data) = self.refresh_load_data(pipeline_id) else {
            return warn!("{}: Discarding closed pipeline", pipeline_id);
        };
        match self.webviews.get_mut(&webview_id) {
            Some(webview) => {
                webview.session_history.replace_reloader(
                    NeedsToReload::No(pipeline_id),
                    NeedsToReload::Yes(pipeline_id, load_data),
                );
            },
            None => {
                return warn!("{pipeline_id}: Discarding after closure of {webview_id}",);
            },
        };
        self.close_pipeline(pipeline_id, DiscardBrowsingContext::No);
    }

    /// Send a message to script requesting the document associated with this pipeline runs the 'unload' algorithm.
    #[servo_tracing::instrument(skip_all)]
    fn unload_document(&mut self, pipeline_id: PipelineId) {
        if let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) {
            pipeline.set_has_active_document(false);
            if let Some(time) = self.keep_left_pages_for {
                // Those that were left before are due before.
                self.look_for_left_pages_at
                    .get_or_insert_with(|| Instant::now() + time);
            }
            let _ = pipeline
                .event_loop
                .send(ScriptThreadMessage::UnloadDocument(pipeline_id));
        }
    }

    // Close all pipelines at and beneath a given browsing context
    #[servo_tracing::instrument(skip_all)]
    fn close_pipeline(&mut self, pipeline_id: PipelineId, dbc: DiscardBrowsingContext) {
        debug!("{}: Closing", pipeline_id);

        // Sever connection to browsing context
        let Some((webview_id, browsing_context_id)) = self
            .pipelines
            .get(&pipeline_id)
            .map(|pipeline| (pipeline.webview_id, pipeline.browsing_context_id))
        else {
            return warn!("Tried closing unknown pipeline: {pipeline_id:?}");
        };

        if let Some(browsing_context) = self.browsing_contexts.get_mut(&browsing_context_id) {
            browsing_context.pipelines.remove(&pipeline_id);
        }

        // Store information about the browsing contexts to be closed. Then close the
        // browsing contexts, before removing ourself from the pipelines hash map. This
        // ordering is vital - so that if close_browsing_context() ends up closing
        // any child pipelines, they can be removed from the parent pipeline correctly.
        let browsing_contexts_to_close = {
            let mut browsing_contexts_to_close = vec![];

            if let Some(pipeline) = self.pipelines.get(&pipeline_id) {
                browsing_contexts_to_close.extend_from_slice(&pipeline.children);
            }

            browsing_contexts_to_close
        };

        // Remove any child browsing contexts
        for child_browsing_context in &browsing_contexts_to_close {
            self.close_browsing_context(webview_id, *child_browsing_context);
        }

        // Note, we don't remove the pipeline now, we wait for the message to come back from
        // the pipeline.
        let Some(pipeline) = self.pipelines.get_mut(&pipeline_id) else {
            return warn!("fn close_pipeline: {pipeline_id}: Closing twice");
        };
        pipeline.is_closing = true;
        self.look_for_unneeded_processes_at = Some(Instant::now());

        // Sanderling: this must not wait for an answer from the page.
        pipeline.event_loop.forget_page(pipeline_id);

        // Inform script and paint that this pipeline has exited.
        if !pipeline.send_exit_message_to_script(dbc) {
            // The pipeline is now unreachable, so we should consider it gone. We should
            // not try to send any subsequent messages to this pipeline. all() here ensures
            // that `Paint` cleans up the pipeline display immediately without waiting for
            // confirmation from the event loop.
            self.handle_pipeline_exited(pipeline_id, PipelineExitSource::all());
        }

        // Remove this pipeline from pending changes if it hasn't loaded yet.
        if let Some(webview) = self.webviews.get_mut(&webview_id) {
            webview.remove_pending_change_for_pipeline(pipeline_id);
            webview.send_screenshot_readiness_requests_to_pipelines(
                &self.browsing_contexts,
                &self.pipelines,
            );
            webview.handle_screenshot_readiness_response(
                pipeline_id,
                ScreenshotReadinessResponse::NoLongerActive,
                &self.paint_proxy,
            );
        }

        debug!("{}: Closed", pipeline_id);
    }

    // Randomly close a pipeline -if --random-pipeline-closure-probability is set
    fn maybe_close_random_pipeline(&mut self) {
        match self.random_pipeline_closure {
            Some((ref mut rng, probability)) => {
                if probability <= rng.random::<f32>() {
                    return;
                }
            },
            _ => return,
        };
        // In order to get repeatability, we sort the pipeline ids.
        let mut pipeline_ids: Vec<&PipelineId> = self.pipelines.keys().collect();
        pipeline_ids.sort_unstable();
        if let Some((ref mut rng, probability)) = self.random_pipeline_closure &&
            let Some(pipeline_id) = pipeline_ids.choose(rng) &&
            let Some(pipeline) = self.pipelines.get(pipeline_id)
        {
            if self
                .webviews
                .values()
                .any(|webview| webview.pipeline_is_pending(pipeline.id)) &&
                probability <= rng.random::<f32>()
            {
                // We tend not to close pending pipelines, as that almost always
                // results in pipelines being closed early in their lifecycle,
                // and not stressing the constellation as much.
                // https://github.com/servo/servo/issues/18852
                info!("{}: Not closing pending pipeline", pipeline_id);
            } else {
                // Note that we deliberately do not do any of the tidying up
                // associated with closing a pipeline. The constellation should cope!
                warn!("{}: Randomly closing pipeline", pipeline_id);
                pipeline.send_exit_message_to_script(DiscardBrowsingContext::No);
            }
        }
    }

    /// Convert a browsing context to a tree of active pipeline ids, for sending to `Paint`.
    #[servo_tracing::instrument(skip_all)]
    fn browsing_context_to_sendable(
        &self,
        browsing_context_id: BrowsingContextId,
    ) -> Option<SendableFrameTree> {
        self.browsing_contexts
            .get(&browsing_context_id)
            .and_then(|browsing_context| {
                self.pipelines
                    .get(&browsing_context.pipeline_id)
                    .map(|pipeline| {
                        let mut frame_tree = SendableFrameTree {
                            pipeline: pipeline.to_sendable(),
                            children: vec![],
                        };

                        for child_browsing_context_id in &pipeline.children {
                            if let Some(child) =
                                self.browsing_context_to_sendable(*child_browsing_context_id)
                            {
                                frame_tree.children.push(child);
                            }
                        }

                        frame_tree
                    })
            })
    }

    /// Send the frame tree for the given webview to `Paint`.
    #[servo_tracing::instrument(skip_all)]
    fn set_frame_tree_for_webview(&mut self, webview_id: WebViewId) {
        // Note that this function can panic, due to ipc-channel creation failure.
        // avoiding this panic would require a mechanism for dealing
        // with low-resource scenarios.
        let browsing_context_id = BrowsingContextId::from(webview_id);
        let Some(frame_tree) = self.browsing_context_to_sendable(browsing_context_id) else {
            return;
        };

        let new_pipeline_id = frame_tree.pipeline.id;
        let frames = pipelines_in_frames(&frame_tree);

        debug!("{}: Sending frame tree", browsing_context_id);
        self.paint_proxy
            .send(PaintMessage::SetFrameTreeForWebView(webview_id, frame_tree));
        self.update_accessible_frames(webview_id, frames);

        let Some(webview) = self.webviews.get_mut(&webview_id) else {
            return;
        };
        if webview.active_top_level_pipeline_id == Some(new_pipeline_id) {
            return;
        }

        let old_pipeline_id = webview.active_top_level_pipeline_id;
        let old_epoch = webview.active_top_level_pipeline_epoch;
        let new_epoch = old_epoch.next();

        let accessibility_active = webview.accessibility_active;

        webview.active_top_level_pipeline_id = Some(new_pipeline_id);
        webview.active_top_level_pipeline_epoch = new_epoch;

        // Deactivate accessibility in the now-inactive top-level document in the WebView.
        // This ensures that the document stops sending tree updates, since they will be
        // discarded in libservo anyway, and also ensures that when accessibility is
        // reactivated, the document sends the whole accessibility tree from scratch.
        if let Some(old_pipeline_id) = old_pipeline_id {
            self.send_message_to_pipeline(
                old_pipeline_id,
                ScriptThreadMessage::SetAccessibilityActive(old_pipeline_id, false, old_epoch),
                "Set accessibility active after closure",
            );
        }

        // Forward activation to layout for the active top-level document in the WebView.
        // There are two sites like this; this is the navigation (or bfcache traversal) site.
        self.send_message_to_pipeline(
            new_pipeline_id,
            ScriptThreadMessage::SetAccessibilityActive(
                new_pipeline_id,
                accessibility_active,
                new_epoch,
            ),
            "Set accessibility active after closure",
        );
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_media_session_action_msg(&mut self, action: MediaSessionActionType) {
        if let Some(media_session_pipeline_id) = self.active_media_session {
            self.send_message_to_pipeline(
                media_session_pipeline_id,
                ScriptThreadMessage::MediaSessionAction(media_session_pipeline_id, action),
                "Got media session action request after closure",
            );
        } else {
            error!("Got a media session action but no active media session is registered");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_set_scroll_states(&self, pipeline_id: PipelineId, scroll_states: ScrollStateUpdate) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            warn!("Discarding scroll offset update for unknown pipeline");
            return;
        };
        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::SetScrollStates(
                pipeline_id,
                scroll_states,
            ))
        {
            warn!("Could not send scroll offsets to pipeline: {pipeline_id:?}: {error:?}");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn handle_paint_metric(&mut self, pipeline_id: PipelineId, event: PaintMetricEvent) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            warn!("Discarding paint metric event for unknown pipeline");
            return;
        };
        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::PaintMetric(pipeline_id, event))
        {
            warn!("Could not send paint metric event to pipeline: {pipeline_id:?}: {error:?}");
        }
    }

    fn create_canvas_paint_thread(&self) -> Sender<ConstellationCanvasMsg> {
        CanvasPaintThread::start(
            self.paint_proxy.cross_process_paint_api.clone(),
            self.mem_profiler_chan.clone(),
        )
    }

    fn handle_embedder_control_response(
        &self,
        id: EmbedderControlId,
        response: EmbedderControlResponse,
    ) {
        let pipeline_id = id.pipeline_id;
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            warn!("Not sending embedder control response for unknown pipeline {pipeline_id:?}");
            return;
        };

        // Sanderling: The menu can have been open for a while.
        if let EmbedderControlResponse::ContextMenu(Some(action)) = &response {
            use ContextMenuAction::*;
            if matches!(action, Copy | CopyImageLink | CopyLink | Cut | Paste) {
                gateway::note_input(id.webview_id);
            }
            if matches!(action, Paste) {
                pipeline.event_loop.note_paste(id.webview_id);
            }
        }

        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::EmbedderControlResponse(id, response))
        {
            warn!(
                "Could not send embedder control response to pipeline {pipeline_id:?}: {error:?}"
            );
        }
    }

    fn handle_update_pinch_zoom_infos(
        &self,
        pipeline_id: PipelineId,
        pinch_zoom_infos: PinchZoomInfos,
    ) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            warn!("Discarding pinch zoom update for unknown pipeline");
            return;
        };
        if let Err(error) = pipeline
            .event_loop
            .send(ScriptThreadMessage::UpdatePinchZoomInfos(
                pipeline_id,
                pinch_zoom_infos,
            ))
        {
            warn!("Could not send pinch zoom update to pipeline: {pipeline_id:?}: {error:?}");
        }
    }

    #[cfg(feature = "devtools")]
    pub(crate) fn script_to_devtools_callback(
        &self,
    ) -> Option<GenericCallback<ScriptToDevtoolsControlMsg>> {
        self.script_to_devtools_callback
            .get_or_init(|| {
                self.devtools_sender.as_ref().and_then(|devtools_sender| {
                    let devtools_sender = devtools_sender.clone();
                    let callback = GenericCallback::new(move |message| match message {
                        Err(error) => {
                            error!("Cast to ScriptToDevtoolsControlMsg failed ({error}).")
                        },
                        Ok(message) => {
                            if let Err(error) =
                                devtools_sender.send(DevtoolsControlMsg::FromScript(message))
                            {
                                warn!("Sending to devtools failed ({error:?})")
                            }
                        },
                    });
                    match callback {
                        Ok(callback) => Some(callback),
                        Err(error) => {
                            error!("Could not create Devtools communication channel: {error}");
                            None
                        },
                    }
                })
            })
            .clone()
    }

    fn handle_set_network_online_state(&mut self, online: bool) {
        let previously_online = std::mem::replace(&mut self.online, online);
        if previously_online == online {
            return;
        }

        for event_loop in self.event_loops() {
            if let Err(error) = event_loop.send(ScriptThreadMessage::SetNetworkOnlineState(online))
            {
                error!("Could not send network online state to event loop: {error}");
            }
        }

        self.service_workers.set_online(online);
    }
}

impl<STF: ScriptThreadFactory> World for Constellation<STF> {
    fn pages(&self) -> Vec<Page> {
        self.pipelines.values().map(|pipeline| self.page_of(pipeline)).collect()
    }

    fn page(&self, id: PipelineId) -> Option<Page> {
        self.pipelines.get(&id).map(|pipeline| self.page_of(pipeline))
    }

    fn give_ports(&mut self, data: &StructuredSerializedData, process: ScriptEventLoopId) {
        self.port_holders.give(data, process);
    }

    fn load_script(&self, is_private: bool, number: u64, question: ScriptQuestion) {
        let threads = match is_private {
            true => &self.private_resource_threads,
            false => &self.public_resource_threads,
        };
        let callback = GenericCallback::new(move |answer| {
            let answer = answer.unwrap_or(Err(ScriptFailure::Network));
            service_workers::tell(ToWorkers::Script(number, answer));
        });
        let is_sent = callback.is_ok_and(|callback| {
            let message = CoreResourceMsg::LoadServiceWorkerScript(Box::new(question), callback);
            GenericSend::send(threads, message).is_ok()
        });
        if !is_sent {
            service_workers::tell(ToWorkers::Script(number, Err(ScriptFailure::Network)));
        }
    }

    fn navigate(&mut self, page: PipelineId, origin: &ImmutableOrigin, url: ServoUrl) {
        let Some(pipeline) = self.pipelines.get(&page) else {
            return;
        };
        let webview = pipeline.webview_id;
        let old = &pipeline.load_data;
        let load_data = LoadData::new(
            LoadOrigin::Script(MutableOrigin::new(origin.clone()).snapshot()),
            url,
            None,
            Some(page),
            Referrer::NoReferrer,
            ReferrerPolicy::EmptyString,
            None,
            old.inherited_insecure_requests_policy,
            old.inherited_upgrade_insecure_navigations_set.clone(),
            old.has_trustworthy_ancestor_origin,
            old.creation_sandboxing_flag_set,
        );
        let params = pipeline.target_snapshot_params;
        self.schedule_navigation(
            webview,
            page,
            load_data,
            NavigationHistoryBehavior::Auto,
            params,
        );
    }

    fn start_process(
        &mut self,
        partition: &Partition,
        place: &FramePlace,
        url: &ServoUrl,
    ) -> Option<Rc<EventLoop>> {
        if self.shutting_down {
            return None;
        }
        let (key, is_private) = partition;
        let event_loop = match self.take_spare_event_loop(*is_private, url) {
            Some(spare) => spare,
            None => EventLoop::spawn(self, *is_private, url, None)
                .inspect_err(|error| warn!("Could not start a process for a worker: {error}"))
                .ok()?,
        };
        event_loop.add_site_of_worker(&key.origin, place);
        Some(event_loop)
    }

    fn tell_embedder(&self, message: EmbedderMsg) {
        self.embedder_proxy.send(message);
    }

    fn focus(&self, page: PipelineId) {
        if let Some(pipeline) = self.pipelines.get(&page) {
            self.tell_embedder(EmbedderMsg::FocusWebView(pipeline.webview_id, true));
        }
    }

    fn worker_has_ended(&mut self, worker: PipelineId) {
        self.web_locks.remove_page(worker);
        self.look_for_unneeded_processes_at = Some(Instant::now());
        self.tell_caches_client_gone(worker);
        for interested in self.pipeline_interests.values_mut() {
            interested.remove(&worker);
        }
    }

    fn is_online(&self) -> bool {
        self.online
    }
}

/// Sanderling: all pages but the outermost.
fn pipelines_in_frames(tree: &SendableFrameTree) -> HashSet<PipelineId> {
    let mut all = HashSet::new();
    let mut waiting: Vec<_> = tree.children.iter().collect();
    while let Some(frame) = waiting.pop() {
        all.insert(frame.pipeline.id);
        waiting.extend(&frame.children);
    }
    all
}
