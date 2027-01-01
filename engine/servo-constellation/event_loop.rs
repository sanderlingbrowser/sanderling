/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This module contains the `EventLoop` type, which is the constellation's
//! view of a script thread. When an `EventLoop` is dropped, an `ExitScriptThread`
//! message is sent to the script thread, asking it to shut down.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::LazyLock;
#[cfg(feature = "multiprocess")]
use std::sync::atomic::Ordering;

use background_hang_monitor_api::{BackgroundHangMonitorControlMsg, HangAlert};
#[cfg(feature = "multiprocess")]
use embedder_traits::IS_AUTOMATED;
use embedder_traits::ScriptToEmbedderChan;
use embedder_traits::remote_page_filter;
#[cfg(feature = "multiprocess")]
use embedder_traits::resources::ResourceBytes;
use embedder_traits::user_contents::{
    InheritedAddresses, UserContents, UserScript, UserStyleSheet,
};
use layout_api::ScriptThreadFactory;
use log::error;
use media::WindowGLContext;
use script_traits::{InitialScriptState, ScriptThreadMessage};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericReceiver, GenericSender, SendError};
use servo_base::id::{BrowsingContextId, PipelineId, ScriptEventLoopId, WebViewId};
use servo_config::opts;
#[cfg(feature = "multiprocess")]
use servo_config::opts::Opts;
#[cfg(feature = "multiprocess")]
use servo_config::prefs::{self, Preferences};
use servo_constellation_traits::{LoadData, LoadOrigin, ServiceWorkerManagerFactory};
use servo_url::ServoUrl;
use servo_url::origin::{BROWSER_SCHEME, EXTENSION_SCHEME};

use crate::Constellation;
use crate::gateway::{self, Rights};
#[cfg(feature = "multiprocess")]
use crate::style_settings::StyleSettings;

/// Sanderling: process kind for an [`EventLoop`], matching `gateway::Rights`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EventLoopKind {
    /// Web sites.
    Web,
    /// Local `file://` pages.
    Files,
    /// Pages of the extension with this id.
    Extension(String),
    /// The browser's own pages (`sanderling://`).
    Browser,
}

impl EventLoopKind {
    pub(crate) fn for_url(url: &ServoUrl) -> Self {
        match url.scheme() {
            "file" => Self::Files,
            EXTENSION_SCHEME => Self::Extension(url.host_str().unwrap_or_default().to_owned()),
            BROWSER_SCHEME => Self::Browser,
            _ => Self::Web,
        }
    }
}

/// Sanderling: whether `script` is restricted to `chrome-extension://` pages (e.g. an
/// extension's `own_pages` API prelude) and cannot match web pages.
fn is_extension_only_script(script: &UserScript) -> bool {
    let Some(world) = script.world() else {
        return false;
    };
    if !world.in_page {
        return false;
    }
    let inherited = InheritedAddresses::default();
    let Ok(own_url) = ServoUrl::parse(&format!("{EXTENSION_SCHEME}://{}/", world.name)) else {
        return false;
    };
    static HTTPS_PROBE: LazyLock<ServoUrl> =
        LazyLock::new(|| ServoUrl::parse("https://example.com/").expect("valid probe URL"));
    static HTTP_PROBE: LazyLock<ServoUrl> =
        LazyLock::new(|| ServoUrl::parse("http://example.com/").expect("valid probe URL"));
    script.applies_to(own_url.as_url(), &inherited, true) &&
        !script.applies_to(HTTPS_PROBE.as_url(), &inherited, true) &&
        !script.applies_to(HTTP_PROBE.as_url(), &inherited, true)
}

/// Sanderling: whether `script` can apply to any page in a process of `kind`.
pub(crate) fn script_applies_to_kind(script: &UserScript, kind: &EventLoopKind) -> bool {
    let inherited = InheritedAddresses::default();
    match kind {
        EventLoopKind::Extension(ext_id) => {
            // Keep this extension's `own_pages` script (and any unfiltered embedder scripts),
            // while excluding web content scripts and other extensions' `own_pages` scripts.
            ServoUrl::parse(&format!("{EXTENSION_SCHEME}://{ext_id}/"))
                .is_ok_and(|url| script.applies_to(url.as_url(), &inherited, true))
        },
        EventLoopKind::Web => !is_extension_only_script(script),
        EventLoopKind::Files => {
            static FILE_PROBE: LazyLock<ServoUrl> = LazyLock::new(|| {
                ServoUrl::parse("file:///sanderling-probe").expect("valid probe URL")
            });
            script.applies_to(FILE_PROBE.as_url(), &inherited, true)
        },
        EventLoopKind::Browser => {
            static BROWSER_PROBE: LazyLock<ServoUrl> = LazyLock::new(|| {
                ServoUrl::parse(&format!("{BROWSER_SCHEME}://probe/")).expect("valid probe URL")
            });
            script.applies_to(BROWSER_PROBE.as_url(), &inherited, true)
        },
    }
}

/// Sanderling: whether `sheet` can apply to any page in a process of `kind`.
pub(crate) fn stylesheet_applies_to_kind(sheet: &UserStyleSheet, kind: &EventLoopKind) -> bool {
    let Some(filter) = sheet.filter() else {
        return true;
    };
    let inherited = InheritedAddresses::default();
    match kind {
        EventLoopKind::Extension(ext_id) => {
            ServoUrl::parse(&format!("{EXTENSION_SCHEME}://{ext_id}/")).is_ok_and(|url| {
                let url = url.as_url();
                filter
                    .sites
                    .as_ref()
                    .is_none_or(|sites| sites.iter().any(|site| site.matches_site(url))) &&
                    (filter.matches.iter().any(|pattern| pattern.matches_site(url)) ||
                        (filter.globs_are_enough && !filter.include_globs.is_empty()))
            })
        },
        EventLoopKind::Web => {
            let sheet_url = sheet.url();
            if !filter.globs_are_enough &&
                !filter.matches.is_empty() &&
                sheet_url.scheme() == EXTENSION_SCHEME &&
                let Some(host) = sheet_url.host_str() &&
                let Ok(own_url) = ServoUrl::parse(&format!("{EXTENSION_SCHEME}://{host}/")) &&
                filter
                    .matches
                    .iter()
                    .all(|pattern| pattern.matches_site(own_url.as_url()))
            {
                return false;
            }
            true
        },
        EventLoopKind::Files => {
            static FILE_PROBE: LazyLock<ServoUrl> = LazyLock::new(|| {
                ServoUrl::parse("file:///sanderling-probe").expect("valid probe URL")
            });
            filter.applies_to(FILE_PROBE.as_url(), &inherited, true)
        },
        EventLoopKind::Browser => {
            static BROWSER_PROBE: LazyLock<ServoUrl> = LazyLock::new(|| {
                ServoUrl::parse(&format!("{BROWSER_SCHEME}://probe/")).expect("valid probe URL")
            });
            filter.applies_to(BROWSER_PROBE.as_url(), &inherited, true)
        },
    }
}

/// Sanderling: filter `UserContents` to only scripts and stylesheets relevant to `kind`.
pub(crate) fn filter_user_contents_for_kind(
    contents: &UserContents,
    kind: &EventLoopKind,
) -> UserContents {
    UserContents {
        scripts: contents
            .scripts
            .iter()
            .filter(|script| script_applies_to_kind(script, kind))
            .cloned()
            .collect(),
        stylesheets: contents
            .stylesheets
            .iter()
            .filter(|sheet| stylesheet_applies_to_kind(sheet, kind))
            .cloned()
            .collect(),
    }
}

/// <https://html.spec.whatwg.org/multipage/#event-loop>
pub struct EventLoop {
    script_chan: GenericSender<ScriptThreadMessage>,
    id: ScriptEventLoopId,
    /// When running in another process, this is an `IpcSender` to the BackgroundHangMonitor
    /// on the other side of the process boundary. When running in the same process, the
    /// BackgroundHangMonitor is shared among all [`EventLoop`]s so this will be `None`.
    background_hang_monitor_sender: Option<GenericSender<BackgroundHangMonitorControlMsg>>,
    /// Sanderling: the webviews that this one has or had pages of.
    webviews: remote_page_filter::WebViews,
    /// Sanderling: what its process may ask for. `None` if it has no process of its own.
    rights: Option<Rights>,
    /// Sanderling: what kind of pages run here (set in both single-process and multiprocess).
    kind: EventLoopKind,
    /// Sanderling: whether this event loop's process or script thread has crashed.
    crashed: Cell<bool>,
    /// Sanderling: the first page here, and whether there have been others.
    pages: Cell<(Option<PipelineId>, bool)>,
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
    pub(crate) fn spawn<STF: ScriptThreadFactory, SWF: ServiceWorkerManagerFactory>(
        constellation: &mut Constellation<STF, SWF>,
        is_private: bool,
        url: &ServoUrl,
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

        // Sanderling: filter initial UserContents by process kind and omit empty managers so
        // extension processes do not receive/compile web content scripts and vice versa.
        let kind = EventLoopKind::for_url(url);
        let user_contents_for_manager_id = constellation
            .user_contents_for_manager_id
            .iter()
            .filter_map(|(&id, contents)| {
                let filtered = filter_user_contents_for_kind(contents, &kind);
                (!filtered.scripts.is_empty() || !filtered.stylesheets.is_empty())
                    .then_some((id, filtered))
            })
            .collect();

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
            namespace_request_sender: constellation.namespace_ipc_sender.clone(),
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
            pipeline_namespace_id: constellation.next_pipeline_namespace_id(),
            cross_process_paint_api: match rights {
                Some(rights) => gateway::painter(&constellation.paint_proxy, rights),
                None => paint_api.clone(),
            },
            #[cfg(feature = "webgl")]
            webgl_chan: constellation
                .webgl_threads
                .as_ref()
                .map(|threads| threads.pipeline()),
            webxr_registry: constellation.webxr_registry.clone(),
            player_context: WindowGLContext::get(),
            privileged_urls: constellation.privileged_urls.clone(),
            user_contents_for_manager_id,
            online: constellation.online(),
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
        event_loop.kind = kind;
        let event_loop = Rc::new(event_loop);
        constellation.add_event_loop(&event_loop);
        Ok(event_loop)
    }

    fn spawn_in_thread<STF: ScriptThreadFactory, SWF: ServiceWorkerManagerFactory>(
        constellation: &mut Constellation<STF, SWF>,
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
            rights: None,
            kind: EventLoopKind::Web,
            crashed: Cell::new(false),
            pages: Default::default(),
            dont_send_or_sync: PhantomData,
        }
    }

    #[cfg(feature = "multiprocess")]
    fn spawn_in_process<STF: ScriptThreadFactory, SWF: ServiceWorkerManagerFactory>(
        constellation: &mut Constellation<STF, SWF>,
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
                broken_image_icon_data: constellation.broken_image_icon_data.clone(),
                media_host: sanderling_media::Host::new(),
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
            rights: None,
            kind: EventLoopKind::Web,
            crashed: Cell::new(false),
            pages: Default::default(),
            dont_send_or_sync: PhantomData,
        })
    }

    pub(crate) fn id(&self) -> ScriptEventLoopId {
        self.id
    }

    /// Sanderling: what kind of pages run in this event loop.
    pub(crate) fn kind(&self) -> &EventLoopKind {
        &self.kind
    }

    /// Sanderling: whether this event loop's process or script thread has crashed.
    pub(crate) fn has_crashed(&self) -> bool {
        self.crashed.get()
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

    /// Sanderling: whether a process that has no pages yet can be for this address.
    pub(crate) fn is_right_kind_for(&self, url: &ServoUrl) -> bool {
        (self.rights.as_ref()).is_some_and(|rights| rights.is_same_kind(&Rights::for_url(url)))
    }

    /// Sanderling: gives the process the site of this page. Call this before it hears of the page.
    pub(crate) fn add_page(&self, page: PipelineId, load: &LoadData) {
        if let Some(rights) = &self.rights {
            rights.add_page(page, load);
        }
    }

    /// Sanderling: call this for each page that is loaded here.
    pub(crate) fn note_page(&self, page: PipelineId) {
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
        self.crashed.set(true);
        if let Some(rights) = &self.rights {
            rights.note_crash();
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

    /// Send a message to the event loop.
    pub fn send(&self, msg: ScriptThreadMessage) -> Result<(), SendError> {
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
    /// Sanderling: [`IS_AUTOMATED`] in the browser.
    pub is_automated: bool,
    /// The broken image icon data that is used to create an image to show in place of broken images.
    pub broken_image_icon_data: ResourceBytes,
    /// Sanderling: the process has no decoders and no device for sound.
    pub media_host: Option<sanderling_media::Host>,
    /// Sanderling: the browser's ad blocker, if there is one.
    pub page_filter: Option<remote_page_filter::Connection>,
}
