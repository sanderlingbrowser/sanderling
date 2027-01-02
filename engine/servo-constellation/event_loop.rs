/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This module contains the `EventLoop` type, which is the constellation's
//! view of a script thread. When an `EventLoop` is dropped, an `ExitScriptThread`
//! message is sent to the script thread, asking it to shut down.

use std::cell::Cell;
#[cfg(feature = "webgpu")]
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
#[cfg(feature = "multiprocess")]
use std::sync::atomic::Ordering;

use background_hang_monitor_api::{BackgroundHangMonitorControlMsg, HangAlert};
#[cfg(feature = "multiprocess")]
use embedder_traits::{HAS_PUSH, IS_AUTOMATED, REDUCES_MOTION, SKIPS_ANIMATIONS, TOUCH_POINTS};
use embedder_traits::ScriptToEmbedderChan;
use embedder_traits::{debugging, remote_page_filter};
#[cfg(feature = "multiprocess")]
use embedder_traits::resources::ResourceBytes;
use layout_api::ScriptThreadFactory;
use log::error;
use media::WindowGLContext;
use net_traits::cookie_context::FramePlace;
#[cfg(feature = "webgpu")]
use rustc_hash::FxHashSet;
use script_traits::{InitialScriptState, ScriptThreadMessage};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericReceiver, GenericSender, SendError};
use servo_base::id::{BrowsingContextId, PipelineId, ScriptEventLoopId, WebViewId};
use servo_config::opts;
#[cfg(feature = "multiprocess")]
use servo_config::opts::Opts;
#[cfg(feature = "multiprocess")]
use servo_config::prefs::{self, Preferences};
use servo_constellation_traits::{LoadData, LoadOrigin, ProcessOwner};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::Constellation;
use crate::gateway::{self, Rights};
#[cfg(feature = "multiprocess")]
use crate::style_settings::StyleSettings;

/// <https://html.spec.whatwg.org/multipage/#event-loop>
pub struct EventLoop {
    script_chan: GenericSender<ScriptThreadMessage>,
    id: ScriptEventLoopId,
    /// When running in another process, this is an `IpcSender` to the BackgroundHangMonitor
    /// on the other side of the process boundary. When running in the same process, the
    /// BackgroundHangMonitor is shared among all [`EventLoop`]s so this will be `None`.
    background_hang_monitor_sender: Option<GenericSender<BackgroundHangMonitorControlMsg>>,
    /// Sanderling: its pages, for deciding whose sound it plays.
    media_pages: sanderling_media::capture::Pages,
    /// Sanderling: the webviews that this one has or had pages of.
    webviews: remote_page_filter::WebViews,
    /// Sanderling: what its process may ask for. `None` if it has no process of its own.
    rights: Option<Rights>,
    /// Sanderling: the first page here, and whether there have been others.
    pages: Cell<(Option<PipelineId>, bool)>,
    /// Sanderling: the process with WebGPU for the pages here, once one has asked for it.
    #[cfg(feature = "webgpu")]
    webgpu: RefCell<Option<webgpu::apart::Site>>,
    /// Sanderling: the pages here that nobody has closed yet.
    #[cfg(feature = "webgpu")]
    open_pages: RefCell<FxHashSet<PipelineId>>,
    dont_send_or_sync: PhantomData<Rc<()>>,
}

impl Drop for EventLoop {
    fn drop(&mut self) {
        self.send_message_to_background_hang_monitor(&BackgroundHangMonitorControlMsg::Exit);

        if let Err(error) = self.script_chan.send(ScriptThreadMessage::ExitScriptThread) {
            error!("Did not successfully request EventLoop exit: {error}");
        }
    }
}

impl EventLoop {
    pub(crate) fn spawn<STF: ScriptThreadFactory>(
        constellation: &mut Constellation<STF>,
        is_private: bool,
        url: &ServoUrl,
        debugger: Option<debugging::Connection>,
    ) -> Result<Rc<Self>, SendError> {
        let (script_chan, script_port) =
            servo_base::generic_channel::channel().expect("Pipeline script chan");

        let embedder_chan = constellation.embedder_proxy.sender.clone();
        let eventloop_waker = constellation.embedder_proxy.event_loop_waker.clone();
        // Sanderling: a process gets channels of its own, on which its messages are checked.
        let checked_rights = opts::get().multiprocess.then(|| Rights::for_url(url));
        if is_private && let Some(rights) = &checked_rights {
            rights.store_no_code();
        }
        let rights = checked_rights.as_ref();
        let script_to_embedder_sender = match rights {
            Some(rights) => gateway::embedder(embedder_chan, eventloop_waker, rights),
            None => ScriptToEmbedderChan::new(embedder_chan, eventloop_waker),
        };

        let resource_threads = if is_private {
            constellation.private_resource_threads.clone()
        } else {
            constellation.public_resource_threads.clone()
        };
        let storage_threads = if is_private {
            constellation.private_storage_threads.clone()
        } else {
            constellation.public_storage_threads.clone()
        };

        let system_font_service = constellation.system_font_service.to_sender();
        let paint_api = &constellation.paint_proxy.cross_process_paint_api;

        let pipeline_namespace_id = constellation.next_pipeline_namespace_id();
        if let Some(rights) = rights {
            rights.set_namespace(pipeline_namespace_id);
        }

        let checked_painter = rights.map(|rights| {
            let images = &constellation.webrender_external_image_id_manager;
            gateway::painter(&constellation.paint_proxy, images, rights)
        });

        let event_loop_id = ScriptEventLoopId::new();
        let initial_script_state = InitialScriptState {
            id: event_loop_id,
            script_to_constellation_sender: match rights {
                Some(rights) => gateway::constellation(
                    constellation.page_process_sender.clone(),
                    event_loop_id,
                    rights,
                ),
                None => constellation.script_sender.clone(),
            },
            script_to_embedder_sender,
            namespace_request_sender: match rights {
                Some(rights) => {
                    gateway::namespaces(constellation.namespace_ipc_sender.clone(), rights)
                },
                None => constellation.namespace_ipc_sender.clone(),
            },
            #[cfg(feature = "devtools")]
            devtools_server_sender: constellation.script_to_devtools_callback(),
            #[cfg(feature = "bluetooth")]
            bluetooth_sender: constellation.bluetooth_ipc_sender.clone(),
            system_font_service: match rights {
                Some(rights) => gateway::font_service(system_font_service, rights),
                None => system_font_service,
            },
            resource_threads: match rights {
                Some(rights) => gateway::resource_threads(resource_threads, rights),
                None => resource_threads,
            },
            storage_threads: match rights {
                Some(rights) => gateway::storage_threads(storage_threads, rights),
                None => storage_threads,
            },
            time_profiler_sender: constellation.time_profiler_chan.clone(),
            memory_profiler_sender: constellation.mem_profiler_chan.clone(),
            constellation_to_script_sender: script_chan,
            constellation_to_script_receiver: script_port,
            pipeline_namespace_id,
            cross_process_paint_api: checked_painter.as_ref().unwrap_or(paint_api).clone(),
            #[cfg(feature = "webgl")]
            webgl_chan: constellation
                .webgl_threads
                .as_ref()
                .map(|threads| threads.pipeline()),
            webxr_registry: constellation.webxr_registry.clone(),
            player_context: WindowGLContext::get(),
            privileged_urls: constellation.privileged_urls.clone(),
            user_contents_for_manager_id: constellation.user_contents_for_manager_id.clone(),
            online: constellation.online(),
            debugger,
        };

        #[cfg(feature = "multiprocess")]
        let event_loop = if opts::get().multiprocess {
            Self::spawn_in_process(constellation, initial_script_state)?
        } else {
            Self::spawn_in_thread(constellation, initial_script_state)
        };
        #[cfg(not(feature = "multiprocess"))]
        let event_loop = Self::spawn_in_thread(constellation, initial_script_state);

        let mut event_loop = event_loop;
        event_loop.rights = checked_rights;
        if let Some(painter) = checked_painter {
            constellation.painters_of_processes.insert(event_loop_id, painter);
        }
        let event_loop = Rc::new(event_loop);
        constellation.add_event_loop(&event_loop);
        Ok(event_loop)
    }

    fn spawn_in_thread<STF: ScriptThreadFactory>(
        constellation: &mut Constellation<STF>,
        initial_script_state: InitialScriptState,
    ) -> Self {
        let script_chan = initial_script_state.constellation_to_script_sender.clone();
        let id = initial_script_state.id;
        let background_hang_monitor_register = constellation
            .background_monitor_register
            .clone()
            .expect("Couldn't start content, no background monitor has been initiated");
        let join_handle = STF::create(
            initial_script_state,
            constellation.layout_factory.clone(),
            constellation.image_cache_factory.clone(),
            background_hang_monitor_register,
        );
        constellation.add_event_loop_join_handle(join_handle);

        Self {
            script_chan,
            id,
            background_hang_monitor_sender: None,
            webviews: Default::default(),
            media_pages: Default::default(),
            rights: None,
            pages: Default::default(),
            #[cfg(feature = "webgpu")]
            webgpu: Default::default(),
            #[cfg(feature = "webgpu")]
            open_pages: Default::default(),
            dont_send_or_sync: PhantomData,
        }
    }

    #[cfg(feature = "multiprocess")]
    fn spawn_in_process<STF: ScriptThreadFactory>(
        constellation: &mut Constellation<STF>,
        initial_script_state: InitialScriptState,
    ) -> Result<Self, SendError> {
        let script_chan = initial_script_state.constellation_to_script_sender.clone();
        let id = initial_script_state.id;

        let (background_hand_monitor_sender, backgrond_hand_monitor_receiver) =
            servo_base::generic_channel::channel().expect("Sampler chan");
        let (lifeline_sender, lifeline_receiver) =
            servo_base::generic_channel::channel().expect("Failed to create lifeline channel");
        let (browser_sender, browser_receiver) =
            servo_base::generic_channel::channel().expect("Failed to create browser channel");

        let webviews = remote_page_filter::WebViews::default();
        let media_pages = sanderling_media::capture::Pages::default();

        let process = crate::sandboxing::spawn_multiprocess(
            crate::UnprivilegedContent::ScriptEventLoop(NewScriptEventLoopProcessInfo {
                initial_script_state,
                constellation_to_bhm_receiver: backgrond_hand_monitor_receiver,
                bhm_to_constellation_sender: constellation.background_hang_monitor_sender.clone(),
                lifeline_sender,
                browser_receiver,
                opts: (*opts::get()).clone(),
                prefs: Box::new(prefs::get().clone()),
                style_settings: StyleSettings::current(),
                is_automated: IS_AUTOMATED.load(Ordering::Relaxed),
                reduces_motion: REDUCES_MOTION.load(Ordering::Relaxed),
                touch_points: TOUCH_POINTS.load(Ordering::Relaxed),
                skips_animations: SKIPS_ANIMATIONS.load(Ordering::Relaxed),
                has_push: HAS_PUSH.load(Ordering::Relaxed),
                broken_image_icon_data: constellation.broken_image_icon_data.clone(),
                media_host: sanderling_media::Host::new(
                    Some(Box::new(move || crate::sandboxing::start_decoders(id))),
                    media_pages.clone(),
                ),
                page_filter: remote_page_filter::answer(webviews.clone()),
            }),
        )?;

        let crossbeam_receiver = lifeline_receiver.route_preserving_errors();
        constellation
            .process_manager
            .add(crossbeam_receiver, process, Some(id), Some(browser_sender));

        Ok(Self {
            script_chan,
            id,
            background_hang_monitor_sender: Some(background_hand_monitor_sender),
            webviews,
            media_pages,
            rights: None,
            pages: Default::default(),
            #[cfg(feature = "webgpu")]
            webgpu: Default::default(),
            #[cfg(feature = "webgpu")]
            open_pages: Default::default(),
            dont_send_or_sync: PhantomData,
        })
    }

    pub(crate) fn id(&self) -> ScriptEventLoopId {
        self.id
    }

    /// Sanderling: call this before the event loop hears of a page in this webview.
    pub(crate) fn add_webview(&self, webview: WebViewId) {
        self.webviews.add(webview);
        // The gateway keeps its own copy so it can refuse a message that names a webview this
        // process has no page in.
        if let Some(rights) = &self.rights {
            rights.note_webview(webview);
        }
    }

    /// Sanderling: whose pages its process has.
    pub(crate) fn owner(&self) -> ProcessOwner {
        self.rights.as_ref().map_or(ProcessOwner::Nobody, Rights::owner)
    }

    /// Sanderling: whether a process that has no pages yet can be for this address.
    pub(crate) fn is_right_kind_for(&self, url: &ServoUrl) -> bool {
        (self.rights.as_ref()).is_some_and(|rights| rights.is_same_kind(&Rights::for_url(url)))
    }

    /// Sanderling: whether this page can go here without two sites sharing a process.
    pub(crate) fn has_room_for(&self, load: &LoadData) -> bool {
        (self.rights.as_ref()).is_none_or(|rights| rights.has_room_for(load))
    }

    /// Sanderling: gives the process the site of this page. Call this before it hears of the page.
    pub(crate) fn add_page(&self, page: PipelineId, webview: WebViewId, load: &LoadData) {
        if let Some(rights) = &self.rights {
            rights.add_page(page, webview, load);
        }
    }

    /// Sanderling: call this when the page of a frame in a page here goes to another process, which
    /// is then the only one that draws it.
    pub(crate) fn note_page_elsewhere(&self, page: PipelineId) {
        if let Some(rights) = &self.rights {
            rights.note_page_elsewhere(page);
        }
    }

    /// Sanderling: call this when the page is gone.
    pub(crate) fn forget_page(&self, page: PipelineId) {
        self.media_pages.closed(page);
        // The page may wait for the process with WebGPU, and could never say that it is done if that
        // one stands still.
        #[cfg(feature = "webgpu")]
        {
            let mut open_pages = self.open_pages.borrow_mut();
            if open_pages.remove(&page) && open_pages.is_empty() {
                self.webgpu.take();
            }
        }
    }

    /// Sanderling: call this for each page that is loaded here.
    pub(crate) fn note_page(&self, page: PipelineId, webview: WebViewId, url: &ServoUrl) {
        let origin = url.origin().ascii_serialization().into_owned();
        self.media_pages.opened(page, webview, origin);
        #[cfg(feature = "webgpu")]
        self.open_pages.borrow_mut().insert(page);
        if let Some(rights) = &self.rights {
            rights.note_page(page, webview);
        }
        let (first, has_others) = self.pages.get();
        self.pages.set(match first {
            None => (Some(page), has_others),
            Some(first) => (Some(first), has_others || first != page),
        });
    }

    /// Sanderling: whether there has never been another page here.
    pub(crate) fn is_only_for(&self, page: PipelineId) -> bool {
        self.pages.get() == (Some(page), false)
    }

    /// Sanderling: call this when the process has crashed.
    pub(crate) fn note_crash(&self) {
        if let Some(rights) = &self.rights {
            rights.note_crash();
        }
    }

    /// Sanderling: whether a worker of this origin can run here.
    pub(crate) fn can_have(&self, origin: &ImmutableOrigin) -> bool {
        (self.rights.as_ref()).is_none_or(|rights| rights.can_have(origin))
    }

    /// Sanderling: makes a process without pages one for a service worker.
    pub(crate) fn add_site_of_worker(&self, origin: &ImmutableOrigin, place: &FramePlace) {
        if let Some(rights) = &self.rights {
            rights.add_site_of_worker(origin, place);
        }
    }

    /// Sanderling: call this before the process hears of the service worker.
    pub(crate) fn add_worker(&self, worker: PipelineId) {
        if let Some(rights) = &self.rights {
            rights.add_worker(worker);
        }
    }

    pub(crate) fn remove_worker(&self, worker: PipelineId) {
        if let Some(rights) = &self.rights {
            rights.remove_worker(worker);
        }
    }

    /// Sanderling: call this when the page is gone.
    pub(crate) fn remove_page(&self, page: PipelineId) {
        if let Some(rights) = &self.rights {
            rights.remove_page(page);
        }
    }

    /// Sanderling: call this before asking for a load in a frame, which another process may have
    /// asked for.
    pub(crate) fn add_frame_load(&self, frame: BrowsingContextId, load: &LoadData) {
        if let Some(rights) = &self.rights {
            rights.add_frame_load(frame, load);
        }
    }

    /// Sanderling: the user has let go of files over a page here.
    pub(crate) fn note_drop(&self, webview: WebViewId) {
        if let Some(rights) = &self.rights {
            rights.note_drop(webview);
        }
    }

    /// Sanderling: the user has pasted into a page here.
    pub(crate) fn note_paste(&self, webview: WebViewId) {
        if let Some(rights) = &self.rights {
            rights.note_paste(webview);
        }
    }

    /// Sanderling: whether a page may run here that gets its origin from what loads it.
    pub(crate) fn may_run(&self, origin: &LoadOrigin) -> bool {
        match (&self.rights, origin) {
            (Some(rights), LoadOrigin::Script(origin)) => rights.can_have(origin.immutable()),
            _ => true,
        }
    }

    /// Sanderling: where pages here send what they want from WebGPU. Starts its process, also again
    /// after a crash. `None` if that is not possible.
    #[cfg(feature = "webgpu")]
    pub(crate) fn webgpu(
        &self,
        paint_api: &paint_api::CrossProcessPaintApi,
        ids: &paint_api::WebRenderExternalImageIdManager,
        fronts: &webgpu::apart::WebGLFronts,
    ) -> Option<webgpu_traits::WebGPU> {
        let mut site = self.webgpu.borrow_mut();
        if let Some(webgpu) = site.as_ref().and_then(webgpu::apart::Site::channel) {
            return Some(webgpu);
        }
        #[cfg(feature = "multiprocess")]
        let start = opts::get().multiprocess.then_some(crate::sandboxing::start_webgpu as _);
        #[cfg(not(feature = "multiprocess"))]
        let start = None;
        let (new, messages) = webgpu::apart::Site::start(
            start,
            paint_api.clone(),
            ids.clone(),
            fronts.clone(),
            site.as_ref(),
        )?;
        self.send(ScriptThreadMessage::SetWebGPUPort(messages)).ok()?;
        site.insert(new).channel()
    }

    /// Sanderling: sends this after [`Self::webgpu`] has said that somebody is there.
    #[cfg(feature = "webgpu")]
    pub(crate) fn send_to_webgpu(&self, request: webgpu_traits::WebGPURequest) {
        if let Some(site) = self.webgpu.borrow().as_ref() {
            site.send(request);
        }
    }

    /// Send a message to the event loop.
    pub fn send(&self, msg: ScriptThreadMessage) -> Result<(), SendError> {
        // Sanderling: the process may have what the browser tells it about.
        if let Some(rights) = &self.rights {
            match &msg {
                ScriptThreadMessage::UpdateHistoryState(_, state, ..) => {
                    rights.note_history_states(state);
                },
                ScriptThreadMessage::RemoveHistoryStates(_, states) => {
                    rights.note_history_states(states);
                },
                _ => {},
            }
        }
        self.script_chan.send(msg)
    }

    /// If this is [`EventLoop`] is in another process, send a message to its `BackgroundHangMonitor`,
    /// otherwise do nothing.
    pub(crate) fn send_message_to_background_hang_monitor(
        &self,
        message: &BackgroundHangMonitorControlMsg,
    ) {
        if let Some(background_hang_monitor_sender) = &self.background_hang_monitor_sender &&
            let Err(error) = background_hang_monitor_sender.send(message.clone())
        {
            error!("Could not send message ({message:?}) to BHM: {error}");
        }
    }
}

/// All of the information necessary to create a new script [`EventLoop`] in a new process.
#[derive(Deserialize, Serialize)]
#[cfg(feature = "multiprocess")]
pub struct NewScriptEventLoopProcessInfo {
    pub initial_script_state: InitialScriptState,
    pub constellation_to_bhm_receiver: GenericReceiver<BackgroundHangMonitorControlMsg>,
    pub bhm_to_constellation_sender: GenericSender<HangAlert>,
    pub lifeline_sender: GenericSender<()>,
    /// Sanderling: disconnects when the browser is gone, also after a crash. Nothing is sent.
    pub browser_receiver: GenericReceiver<()>,
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub style_settings: StyleSettings,
    /// Sanderling: [`SKIPS_ANIMATIONS`] in the browser.
    pub skips_animations: bool,
    /// Sanderling: [`HAS_PUSH`] in the browser.
    pub has_push: bool,
    /// Sanderling: [`IS_AUTOMATED`] in the browser.
    pub is_automated: bool,
    /// Sanderling: [`REDUCES_MOTION`] in the browser.
    pub reduces_motion: bool,
    /// Sanderling: [`TOUCH_POINTS`] in the browser.
    pub touch_points: u8,
    /// The broken image icon data that is used to create an image to show in place of broken images.
    pub broken_image_icon_data: ResourceBytes,
    /// Sanderling: the process has no decoders and no device for sound.
    pub media_host: Option<sanderling_media::Host>,
    /// Sanderling: the browser's ad blocker, if there is one.
    pub page_filter: Option<remote_page_filter::Connection>,
}
