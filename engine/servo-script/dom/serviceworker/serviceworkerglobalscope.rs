/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use content_security_policy::PolicyDisposition;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, never, unbounded};
#[cfg(feature = "devtools")]
use devtools_traits::DevtoolScriptControlMsg;
use dom_struct::dom_struct;
use fonts::FontContext;
use js::context::JSContext;
use js::realm::CurrentRealm;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::cookie_context::FramePlace;
use net_traits::image_cache::ImageCache;
use net_traits::policy_container::PolicyContainer;
use net_traits::request::{
    CredentialsMode, Destination, InsecureRequestsPolicy, Origin, PreloadedResources, Referrer,
    RequestClient,
};
use rustc_hash::FxBuildHasher;
use script_bindings::cell::DomRefCell;
use script_bindings::interfaces::HasOrigin;
use script_bindings::trace::RootedTraceableBox;
use servo_base::generic_channel::GenericReceiver;
use servo_base::id::{PipelineId, ScriptEventLoopId, WebViewId};
use servo_constellation_traits::service_workers::{
    FromServiceWorker, NewServiceWorker, ServiceWorkerMessage, ServiceWorkerNumber,
    ServiceWorkerType, ToServiceWorker,
};
use servo_constellation_traits::{
    ScriptToConstellationMessage, ScriptToConstellationSender, WorkerGlobalScopeInit,
};
use servo_url::{ImmutableOrigin, MutableOrigin, ServoUrl};
use style::thread_state::{self, ThreadState};

use crate::dom::abstractworker::WorkerScriptMsg;
use crate::dom::abstractworkerglobalscope::{WorkerEventLoopMethods, run_worker_event_loop};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding;
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding::ServiceWorkerGlobalScopeMethods;
use crate::dom::bindings::codegen::Bindings::WorkerBinding::WorkerType;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::HashMapTracedValues;
use crate::dom::clients::Clients;
use crate::dom::dedicatedworkerglobalscope::{AutoWorkerReset, fetch_a_classic_worker_script};
use crate::dom::eventtarget::EventTarget;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::extendablemessageevent::ExtendableMessageEvent;
use crate::dom::fetchevent::FetchEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlscriptelement::Script;
use crate::dom::installevent::InstallEvent;
use crate::dom::notificationevent::NotificationEvent;
use crate::dom::promise::RootedPromise;
use crate::dom::pushevent::PushEvent;
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::serviceworkerregistration::ServiceWorkerRegistration;
#[cfg(feature = "webgpu")]
use crate::dom::webgpu::identityhub::IdentityHub;
use crate::dom::worker::TrustedWorkerAddress;
use crate::dom::workerglobalscope::WorkerGlobalScope;
use crate::messaging::{CommonScriptMsg, ScriptEventLoopSender};
use crate::realms::enter_auto_realm;
use crate::runtime::script_runtime::{IntroductionType, Runtime, ThreadSafeJSContext};
use crate::scripting::script_module::fetch_a_module_script_graph;
use crate::tasks::task_queue::{QueuedTask, QueuedTaskConversion, TaskQueue};

/// Messages used to control service worker event loop
#[derive(MallocSizeOf)]
pub(crate) enum ServiceWorkerScriptMsg {
    /// Message common to all workers
    CommonWorker(WorkerScriptMsg),
    /// Added for Sanderling: from the browser.
    FromBrowser(#[ignore_malloc_size_of = "Short-lived"] ToServiceWorker),
    /// Wake-up call from the task queue.
    WakeUp,
}

impl QueuedTaskConversion for ServiceWorkerScriptMsg {
    fn pipeline_id(&self) -> Option<PipelineId> {
        // Workers always return None, since the pipeline_id is only used to check for document activity,
        // and this check does not apply to worker event-loops.
        None
    }

    fn into_queued_task(self) -> Option<QueuedTask> {
        let script_msg = match self {
            ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::Common(script_msg)) => script_msg,
            _ => return None,
        };
        let (event_category, task, pipeline_id, task_source) = match script_msg {
            CommonScriptMsg::Task(category, boxed, pipeline_id, task_source) => {
                (category, boxed, pipeline_id, task_source)
            },
            _ => return None,
        };
        Some(QueuedTask {
            worker: None,
            event_category,
            task,
            pipeline_id,
            task_source,
        })
    }

    fn from_queued_task(queued_task: QueuedTask) -> Self {
        let script_msg = CommonScriptMsg::Task(
            queued_task.event_category,
            queued_task.task,
            queued_task.pipeline_id,
            queued_task.task_source,
        );
        ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::Common(script_msg))
    }

    fn inactive_msg() -> Self {
        // Inactive is only relevant in the context of a browsing-context event-loop.
        panic!("Workers should never receive messages marked as inactive");
    }

    fn wake_up_msg() -> Self {
        ServiceWorkerScriptMsg::WakeUp
    }

    fn is_wake_up(&self) -> bool {
        matches!(self, ServiceWorkerScriptMsg::WakeUp)
    }
}

/// Nobody sends any of these. The browser's messages have to stay in the order of the tasks.
pub(crate) enum ServiceWorkerControlMsg {}

pub(crate) enum MixedMessage {
    ServiceWorker(ServiceWorkerScriptMsg),
    #[cfg(feature = "devtools")]
    Devtools(DevtoolScriptControlMsg),
    Timer,
}

/// Tells the browser that the worker has ended, in whatever way: it did not start, the script
/// could not be loaded, it was stopped, or it has panicked.
struct EndGuard {
    sender: ScriptToConstellationSender,
    webview: WebViewId,
    pipeline: PipelineId,
    origin: ImmutableOrigin,
    frame_place: FramePlace,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        let message = ScriptToConstellationMessage::ServiceWorker(
            self.origin.clone(),
            self.frame_place.clone(),
            Box::new(ServiceWorkerMessage::FromWorker(FromServiceWorker::Ended)),
        );
        if let Err(error) = self.sender.send((self.webview, self.pipeline, message)) {
            warn!("Could not tell the browser that a service worker has ended: {error:?}");
        }
    }
}

#[dom_struct]
pub(crate) struct ServiceWorkerGlobalScope {
    workerglobalscope: WorkerGlobalScope,

    /// Only for messages that need one. The worker is not part of a tab.
    #[no_trace]
    webview_for_messages: WebViewId,

    #[no_trace]
    task_queue: TaskQueue<ServiceWorkerScriptMsg>,

    #[no_trace]
    own_sender: Sender<ServiceWorkerScriptMsg>,

    #[no_trace]
    control_receiver: Receiver<ServiceWorkerControlMsg>,

    #[ignore_malloc_size_of = "ImageCache"]
    #[no_trace]
    image_cache: Arc<dyn ImageCache>,

    /// What has come from the browser and was not handled yet. All of it waits until the script
    /// has run for the first time.
    #[ignore_malloc_size_of = "Short-lived"]
    #[no_trace]
    from_browser: RefCell<VecDeque<ToServiceWorker>>,

    /// Whether the script has run.
    has_started: Cell<bool>,

    /// Whether the worker has to end after the events that are not over.
    has_to_stop: Cell<bool>,

    /// How many events of the browser are not over.
    running_events: Cell<usize>,

    /// The `fetch` events that are not over, and those that still wait for the answer to the
    /// request that goes out at the same time.
    fetch_events:
        DomRefCell<HashMapTracedValues<ServiceWorkerNumber, Dom<FetchEvent>, FxBuildHasher>>,

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-clients>
    clients: MutNullableDom<Clients>,

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-registration>
    registration: MutNullableDom<ServiceWorkerRegistration>,

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-serviceworker>
    own_worker: MutNullableDom<ServiceWorker>,
}

impl WorkerEventLoopMethods for ServiceWorkerGlobalScope {
    type WorkerMsg = ServiceWorkerScriptMsg;
    type ControlMsg = ServiceWorkerControlMsg;
    type Event = MixedMessage;

    fn task_queue(&self) -> &TaskQueue<ServiceWorkerScriptMsg> {
        &self.task_queue
    }

    fn handle_event(&self, event: MixedMessage, cx: &mut JSContext) -> bool {
        match event {
            #[cfg(feature = "devtools")]
            MixedMessage::Devtools(msg) => self
                .upcast::<WorkerGlobalScope>()
                .handle_devtools_message(msg, cx),
            MixedMessage::ServiceWorker(msg) => self.handle_script_event(msg, cx),
            MixedMessage::Timer => {},
        }
        true
    }

    fn handle_worker_post_event(
        &self,
        _worker: &TrustedWorkerAddress,
    ) -> Option<AutoWorkerReset<'_>> {
        None
    }

    fn from_control_msg(msg: ServiceWorkerControlMsg) -> MixedMessage {
        match msg {}
    }

    fn from_worker_msg(msg: ServiceWorkerScriptMsg) -> MixedMessage {
        MixedMessage::ServiceWorker(msg)
    }

    #[cfg(feature = "devtools")]
    fn from_devtools_msg(msg: DevtoolScriptControlMsg) -> MixedMessage {
        MixedMessage::Devtools(msg)
    }

    fn from_timer_msg() -> MixedMessage {
        MixedMessage::Timer
    }

    fn control_receiver(&self) -> &Receiver<ServiceWorkerControlMsg> {
        &self.control_receiver
    }
}

impl ServiceWorkerGlobalScope {
    #[expect(clippy::too_many_arguments)]
    fn new(
        cx: &mut JSContext,
        init: WorkerGlobalScopeInit,
        webview_for_messages: WebViewId,
        worker_type: WorkerType,
        worker_url: ServoUrl,
        runtime: Runtime,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        closing: Arc<AtomicBool>,
        image_cache: Arc<dyn ImageCache>,
        #[cfg(feature = "webgpu")] gpu_id_hub: Arc<IdentityHub>,
        insecure_requests_policy: InsecureRequestsPolicy,
        font_context: Arc<FontContext>,
    ) -> DomRoot<ServiceWorkerGlobalScope> {
        let scope = Box::new(ServiceWorkerGlobalScope {
            workerglobalscope: WorkerGlobalScope::new_inherited(
                init,
                DOMString::new(),
                worker_type,
                worker_url,
                runtime,
                None,
                closing,
                #[cfg(feature = "webgpu")]
                gpu_id_hub,
                insecure_requests_policy,
                font_context,
                Some(ScriptEventLoopSender::ServiceWorker(own_sender.clone())),
            ),
            webview_for_messages,
            task_queue: TaskQueue::new(receiver),
            own_sender,
            control_receiver: never(),
            image_cache,
            from_browser: Default::default(),
            has_started: Default::default(),
            has_to_stop: Default::default(),
            running_events: Default::default(),
            fetch_events: Default::default(),
            clients: Default::default(),
            registration: Default::default(),
            own_worker: Default::default(),
        });
        ServiceWorkerGlobalScopeBinding::Wrap::<crate::DomTypeHolder>(cx, &scope.origin(), scope)
    }

    /// <https://w3c.github.io/ServiceWorker/#run-service-worker-algorithm>
    ///
    /// Starts the thread of a worker. If that does not work, or when the worker ends, the browser
    /// hears of it.
    #[expect(unsafe_code)]
    pub(crate) fn run(
        new: NewServiceWorker,
        init: WorkerGlobalScopeInit,
        image_cache: Arc<dyn ImageCache>,
        #[cfg(feature = "webgpu")] gpu_id_hub: Arc<IdentityHub>,
        font_context: Arc<FontContext>,
    ) {
        let event_loop_id = ScriptEventLoopId::installed().expect("Should be in a ScriptThread");
        let end_guard = EndGuard {
            sender: init.script_to_constellation_chan.clone(),
            webview: new.webview,
            pipeline: new.pipeline,
            origin: new.origin.clone(),
            frame_place: new.frame_place.clone(),
        };
        let NewServiceWorker {
            webview,
            worker,
            kind,
            registration,
            origin,
            frame_place,
            policy_container,
            receiver: from_browser,
            ..
        } = new;
        let url = worker.script_url.clone();

        let result = thread::Builder::new()
            .name(format!("SW:{}", url.debug_compact()))
            .spawn(move || {
                // The first one here is dropped last, when all of the worker is gone.
                let _end_guard = end_guard;
                thread_state::initialize(ThreadState::SCRIPT | ThreadState::IN_WORKER);
                ScriptEventLoopId::install(event_loop_id);

                let (own_sender, receiver) = unbounded();
                let event_loop_sender = ScriptEventLoopSender::ServiceWorker(own_sender.clone());
                let runtime = Runtime::new(Some(event_loop_sender.clone()));
                // SAFETY: We are in a new thread, so this first cx.
                // It is OK to have it separated of runtime here,
                // because it will never outlive it (runtime destruction happens at the end of this function)
                let mut cx = unsafe { runtime.cx() };
                let cx = &mut cx;

                let closing = Arc::new(AtomicBool::new(false));
                // The other end is dropped when the worker ends.
                let (_is_running, has_ended) = bounded(0);
                if let Err(error) = forward_messages(
                    from_browser,
                    own_sender.clone(),
                    closing.clone(),
                    runtime.thread_safe_js_context(),
                    has_ended,
                ) {
                    return error!("Could not start a thread for a service worker: {error}");
                }

                let insecure_requests_policy = insecure_requests_policy_of(&policy_container);
                let worker_type = match kind {
                    ServiceWorkerType::Classic => WorkerType::Classic,
                    ServiceWorkerType::Module => WorkerType::Module,
                };
                let global = ServiceWorkerGlobalScope::new(
                    cx,
                    init,
                    webview,
                    worker_type,
                    url.clone(),
                    runtime,
                    own_sender,
                    receiver,
                    closing,
                    image_cache,
                    #[cfg(feature = "webgpu")]
                    gpu_id_hub,
                    insecure_requests_policy,
                    font_context,
                );

                /// A data structure that ensures that a panicking service worker will
                /// always call `clear_js_runtime` in order to prevent it from leaking.
                struct ClearJsRuntime<'a>(&'a WorkerGlobalScope);
                impl Drop for ClearJsRuntime<'_> {
                    fn drop(&mut self) {
                        self.0.upcast::<GlobalScope>().tear_down();
                        self.0.clear_js_runtime();
                    }
                }

                let scope = global.upcast::<WorkerGlobalScope>();
                let _clear_js_runtime = ClearJsRuntime(scope);
                let global_scope = global.upcast::<GlobalScope>();
                scope.set_policy_container(policy_container);

                {
                    // The browser tells every change of these from now on, so they have to be here
                    // before the first one comes.
                    let mut realm = enter_auto_realm(cx, &*global);
                    let cx = &mut realm.current_realm();
                    let registration = global_scope.service_worker_registration(cx, &registration);
                    global.registration.set(Some(&registration));
                    let worker = global_scope.service_worker(cx, &worker);
                    global.own_worker.set(Some(&worker));
                }

                // The worker's own policy says what the script may load, but not whether the
                // script itself may be loaded. That was decided when it was registered.
                let request_client = RequestClient {
                    preloaded_resources: PreloadedResources::default(),
                    policy_container: Arc::new(PolicyContainer::default()),
                    origin: Origin::Origin(origin),
                    is_nested_browsing_context: false,
                    insecure_requests_policy: InsecureRequestsPolicy::DoNotUpgrade,
                    upgrade_insecure_navigations_set: HashSet::default(),
                    has_trustworthy_ancestor_origin: false,
                    network_partition_key: None,
                    frame_place: Some(frame_place),
                };
                match UrlWithBlobClaim::for_url(url) {
                    Err(_) => {
                        error!("The script of a service worker has an address of a blob");
                        global.script_has_run(false);
                    },
                    Ok(url) if worker_type == WorkerType::Classic => fetch_a_classic_worker_script(
                        scope,
                        url,
                        request_client,
                        Destination::ServiceWorker,
                        None,
                        Referrer::NoReferrer,
                    ),
                    Ok(url) => {
                        let worker_scope = DomRoot::from_ref(scope);
                        fetch_a_module_script_graph(
                            cx,
                            global_scope,
                            url,
                            request_client,
                            Destination::ServiceWorker,
                            Referrer::NoReferrer,
                            CredentialsMode::Omit,
                            Some(IntroductionType::WORKER),
                            move |cx, module_tree| {
                                let module_script = module_tree
                                    .map(|module| Script::Module(RootedTraceableBox::new(module)));
                                worker_scope.on_complete(cx, module_script);
                            },
                        );
                    },
                }

                let reporter_name = format!("service-worker-reporter-{}", scope.worker_id());
                global_scope.mem_profiler_chan().run_with_memory_reporting(
                    || {
                        while !scope.is_closing() {
                            run_worker_event_loop(&*global, None, cx);
                        }
                    },
                    reporter_name,
                    event_loop_sender,
                    CommonScriptMsg::CollectReports,
                );
            });
        if let Err(error) = result {
            error!("Could not start the thread of a service worker: {error}");
        }
    }

    /// Called when the script has run for the first time, or if that did not work.
    pub(crate) fn script_has_run(&self, is_fine: bool) {
        if self.has_started.replace(true) {
            return;
        }
        let handles_fetch = is_fine &&
            self.upcast::<EventTarget>()
                .has_listeners_for(&atom!("fetch"));
        self.send_to_browser(FromServiceWorker::Started {
            is_fine,
            handles_fetch,
        });
        if !is_fine {
            return self.upcast::<WorkerGlobalScope>().close();
        }
        // Tasks that the script has queued may come first, but no later message.
        let scope = Trusted::new(self);
        self.upcast::<GlobalScope>()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(handle_first_service_worker_messages: move |cx| {
                scope.root().handle_messages(cx);
            }));
    }

    fn send_to_browser(&self, message: FromServiceWorker) {
        self.upcast::<GlobalScope>()
            .send_to_service_workers(ServiceWorkerMessage::FromWorker(message));
    }

    fn handle_script_event(&self, msg: ServiceWorkerScriptMsg, cx: &mut JSContext) {
        match msg {
            ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::DOMMessage(..)) => {
                warn!("A service worker got a message of another kind of worker");
            },
            ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::Common(msg)) => {
                self.upcast::<WorkerGlobalScope>().process_event(msg, cx);
            },
            ServiceWorkerScriptMsg::FromBrowser(ToServiceWorker::SetOnline(is_online)) => {
                self.upcast::<WorkerGlobalScope>()
                    .set_network_online_state(is_online);
            },
            ServiceWorkerScriptMsg::FromBrowser(message) => {
                self.from_browser.borrow_mut().push_back(message);
                if self.has_started.get() {
                    self.handle_messages(cx);
                }
            },
            ServiceWorkerScriptMsg::WakeUp => {},
        }
    }

    fn handle_messages(&self, cx: &mut JSContext) {
        let scope = self.upcast::<WorkerGlobalScope>();
        while !scope.is_closing() {
            let Some(message) = self.from_browser.borrow_mut().pop_front() else {
                return;
            };
            let mut realm = enter_auto_realm(cx, self);
            let cx = &mut realm.current_realm();
            self.handle_message(cx, message);
            // Each of them is a task.
            scope.perform_a_microtask_checkpoint(cx);
        }
    }

    fn handle_message(&self, cx: &mut CurrentRealm, message: ToServiceWorker) {
        match message {
            ToServiceWorker::Install(number) => InstallEvent::dispatch(cx, self, number),
            // <https://w3c.github.io/ServiceWorker/#activation-algorithm>, step 11.1.
            ToServiceWorker::Activate(number) => {
                let event = ExtendableEvent::new(cx, self, atom!("activate"), false, false);
                event.fire(cx, self, number);
                event.end_if_done();
            },
            ToServiceWorker::Fetch(number, info) => FetchEvent::dispatch(cx, self, number, *info),
            ToServiceWorker::Preload(number, response) => {
                if let Some(event) = self.fetch_event(number) {
                    event.receive_preload(cx, response);
                    if event.upcast::<ExtendableEvent>().number().is_none() {
                        self.forget_fetch_event(number);
                    }
                }
            },
            ToServiceWorker::FetchAborted(number) => {
                if let Some(event) = self.fetch_event(number) {
                    event.abort(cx);
                }
            },
            ToServiceWorker::Message {
                number,
                source,
                origin,
                data,
            } => ExtendableMessageEvent::dispatch(cx, self, number, source, origin, *data),
            ToServiceWorker::Notification {
                number,
                notification,
                act,
            } => NotificationEvent::dispatch(cx, self, number, *notification, act),
            ToServiceWorker::Push(number, data) => PushEvent::dispatch(cx, self, number, data),
            ToServiceWorker::Event(event) => self
                .upcast::<GlobalScope>()
                .handle_service_worker_event(cx, event),
            ToServiceWorker::SetOnline(is_online) => {
                self.upcast::<WorkerGlobalScope>()
                    .set_network_online_state(is_online);
            },
            ToServiceWorker::Ping(number) => {
                self.send_to_browser(FromServiceWorker::EventDone(number, true));
            },
            ToServiceWorker::Stop => {
                self.has_to_stop.set(true);
                self.stop_if_idle();
            },
        }
    }

    pub(crate) fn begin_event(&self) {
        self.running_events.set(self.running_events.get() + 1);
    }

    /// An event is over, with everything that `waitUntil` was given.
    pub(crate) fn end_event(&self, number: ServiceWorkerNumber, is_fine: bool) {
        self.running_events
            .set(self.running_events.get().saturating_sub(1));
        self.send_to_browser(FromServiceWorker::EventDone(number, is_fine));
        if self
            .fetch_event(number)
            .is_some_and(|event| !event.waits_for_preload())
        {
            self.forget_fetch_event(number);
        }
        self.stop_if_idle();
    }

    fn stop_if_idle(&self) {
        if self.has_to_stop.get() && self.running_events.get() == 0 {
            self.upcast::<WorkerGlobalScope>().close();
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn add_fetch_event(&self, number: ServiceWorkerNumber, event: &FetchEvent) {
        self.fetch_events
            .borrow_mut()
            .insert(number, Dom::from_ref(event));
    }

    fn fetch_event(&self, number: ServiceWorkerNumber) -> Option<DomRoot<FetchEvent>> {
        self.fetch_events
            .borrow()
            .get(&number)
            .map(|event| DomRoot::from_ref(&**event))
    }

    fn forget_fetch_event(&self, number: ServiceWorkerNumber) {
        self.fetch_events.borrow_mut().remove(&number);
    }

    pub(crate) fn event_loop_sender(&self) -> ScriptEventLoopSender {
        ScriptEventLoopSender::ServiceWorker(self.own_sender.clone())
    }

    /// Not the tab of the worker, as it has none. See [`NewServiceWorker::webview`].
    pub(crate) fn webview_for_messages(&self) -> WebViewId {
        self.webview_for_messages
    }

    pub(crate) fn image_cache(&self) -> Arc<dyn ImageCache> {
        self.image_cache.clone()
    }

    pub(crate) fn own_worker(&self) -> Option<DomRoot<ServiceWorker>> {
        self.own_worker.get()
    }
}

/// Hands on what the browser says, in a thread of its own. It has to notice that the browser wants
/// the worker to end at once even when the worker's script never does.
fn forward_messages(
    receiver: GenericReceiver<ToServiceWorker>,
    sender: Sender<ServiceWorkerScriptMsg>,
    closing: Arc<AtomicBool>,
    context: ThreadSafeJSContext,
    has_ended: Receiver<()>,
) -> std::io::Result<()> {
    const BETWEEN_INTERRUPTS: Duration = Duration::from_millis(50);
    thread::Builder::new()
        .name("SWMessages".to_owned())
        .spawn(move || {
            while let Ok(message) = receiver.recv() {
                if sender
                    .send(ServiceWorkerScriptMsg::FromBrowser(message))
                    .is_err()
                {
                    return;
                }
            }
            closing.store(true, Ordering::SeqCst);
            let _ = sender.send(ServiceWorkerScriptMsg::WakeUp);
            // One interrupt only ends the script that runs now. There may be more in the same task.
            loop {
                context.request_interrupt_callback();
                match has_ended.recv_timeout(BETWEEN_INTERRUPTS) {
                    Err(RecvTimeoutError::Timeout) => {},
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        })
        .map(|_| ())
}

/// As `Document::insecure_requests_policy`.
fn insecure_requests_policy_of(policy_container: &PolicyContainer) -> InsecureRequestsPolicy {
    let has_to_upgrade = policy_container.csp_list.as_ref().is_some_and(|csp_list| {
        csp_list.0.iter().any(|policy| {
            policy.contains_a_directive_whose_name_is("upgrade-insecure-requests") &&
                policy.disposition == PolicyDisposition::Enforce
        })
    });
    if has_to_upgrade {
        InsecureRequestsPolicy::Upgrade
    } else {
        InsecureRequestsPolicy::DoNotUpgrade
    }
}

impl ServiceWorkerGlobalScopeMethods<crate::DomTypeHolder> for ServiceWorkerGlobalScope {
    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-clients>
    fn Clients(&self, cx: &mut JSContext) -> DomRoot<Clients> {
        self.clients.or_init(|| Clients::new(cx, self.upcast()))
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-registration>
    fn Registration(&self) -> DomRoot<ServiceWorkerRegistration> {
        self.registration
            .get()
            .expect("Is set before the script runs")
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-serviceworker>
    fn ServiceWorker(&self) -> DomRoot<ServiceWorker> {
        self.own_worker
            .get()
            .expect("Is set before the script runs")
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-skipwaiting>
    fn SkipWaiting(&self, cx: &mut JSContext) -> RootedPromise {
        self.upcast::<GlobalScope>()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::FromWorker(FromServiceWorker::SkipWaiting(number))
            })
    }

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-oninstall
    event_handler!(install, GetOninstall, SetOninstall);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onactivate
    event_handler!(activate, GetOnactivate, SetOnactivate);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onfetch
    event_handler!(fetch, GetOnfetch, SetOnfetch);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessage
    event_handler!(message, GetOnmessage, SetOnmessage);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessageerror
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);

    // https://notifications.spec.whatwg.org/#dom-serviceworkerglobalscope-onnotificationclick
    event_handler!(notificationclick, GetOnnotificationclick, SetOnnotificationclick);

    // https://notifications.spec.whatwg.org/#dom-serviceworkerglobalscope-onnotificationclose
    event_handler!(notificationclose, GetOnnotificationclose, SetOnnotificationclose);

    // https://w3c.github.io/push-api/#dom-serviceworkerglobalscope-onpush
    event_handler!(push, GetOnpush, SetOnpush);

    // https://w3c.github.io/push-api/#dom-serviceworkerglobalscope-onpushsubscriptionchange
    event_handler!(pushsubscriptionchange, GetOnpushsubscriptionchange, SetOnpushsubscriptionchange);
}

impl HasOrigin for ServiceWorkerGlobalScope {
    fn origin(&self) -> MutableOrigin {
        self.upcast::<WorkerGlobalScope>().origin()
    }
}
