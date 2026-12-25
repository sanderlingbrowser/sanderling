/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what a process that runs pages may ask of the browser.
//!
//! The sandbox keeps such a process away from the computer, but it has channels to the browser's
//! process, which can do everything. The engine's own scripts only ask for what a page may have. A
//! page that has taken over its process can ask for anything, so what it asks is checked here, on
//! the browser's side. Each process has channels of its own for that, which tell the processes
//! apart.
//!
//! A message that is not allowed is dropped. The engine does not send any, with one exception: a
//! page can name a file as an image, for example. Such a request goes on with an address that
//! leads nowhere, so that the page hears of the failure as usual.
//!
//! A process belongs to the sites of the pages that the browser has put into it, which is one site
//! in most cases. A site is a registered domain, such as `example.com` for `www.example.com`, or an
//! IP address, as the constellation keeps one process for each. The process cannot get at the
//! cookies and other data of any other site, and cannot act as one. The browser adds a site before
//! the process hears of the page ([`Rights::add_page`]).
//!
//! That would be worth nothing if a page could choose which other pages it gets:
//!
//! - Only the browser's own loads of a page may read any answer (`RequestMode::Navigate`), so these
//!   are only for addresses of the process's sites. A redirect to another site ends the load. The
//!   script thread then asks the constellation to load the new address, which goes on in the right
//!   process (`net_traits::page_redirects`, `Constellation::follow_redirect`).
//! - `about:blank` and `about:srcdoc` take over the origin of the page that loads them. They go into
//!   a process that may have this origin, even when the frame around them is of another site.
//!
//! The engine names other sites in these cases, which are allowed:
//!
//! - A page's own request says who has sent the user there: its origin and referrer are those of
//!   another site after a click on a link. The browser knows them, as it has started the load.
//! - When a page in a frame goes to another address, the constellation asks the process of the page
//!   around it to load that in the frame. The answer has to be what the constellation has sent.
//! - The referrer of an imported module is the module that imports it, which can be on any server.
//!
//! The pages of a sandboxed frame are at an address, but have no origin. Their process gets nothing
//! of their site.
//!
//! Not checked:
//!
//! - The answers to requests for images, scripts, styles and so on from other sites go to the
//!   process, although a page cannot read them, just use them. Such requests carry cookies. A page
//!   that has taken over its process can read what a server sends to them.
//! - The state that goes with an entry of the history, and files that the user has picked, are found
//!   by random ids. Who knows an id gets what belongs to it.
//! - A page can open a new tab in the name of the user, as the engine does for a click with the
//!   middle button. The server cannot tell that a site has done it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use crossbeam_channel::Sender;
use embedder_traits::{EmbedderMsg, EventLoopWaker, FilePickerRequest, ScriptToEmbedderChan};
use fonts_traits::{SystemFontServiceMessage, SystemFontServiceProxySender};
use http::Method;
use log::warn;
use net_traits::cookie_context::FramePlace;
use net_traits::filemanager_thread::FileManagerThreadMsg;
use net_traits::pub_domains::Site;
use net_traits::request::{
    Destination, Origin, RedirectMode, Referrer, RequestBuilder, RequestMode,
};
use net_traits::{CookieSource, CoreResourceMsg, ResourceThreads};
use paint_api::{CrossProcessPaintApi, PaintMessage, PaintProxy};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericCallback, GenericSender, SendError};
use servo_base::id::{BrowsingContextId, PipelineId, ScriptEventLoopId, WebViewId};
use servo_config::pref;
use servo_constellation_traits::{
    IFrameLoadInfoWithData, LoadData, LoadOrigin, ScriptToConstellationMessage,
};
use servo_url::origin::EXTENSION_SCHEME;
use servo_url::{Host, ImmutableOrigin, ServoUrl};
use storage_traits::StorageThreads;
use storage_traits::cache_storage::CacheStorageThreadMessage;
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::WebStorageThreadMsg;

/// How long after a key or a click a page may read the clipboard.
const PASTE_TIME: Duration = Duration::from_secs(2);

/// How many loads in frames are remembered while the process has not answered.
const MAX_FRAME_LOADS: usize = 64;

/// What a process may do. The browser decides that. Clones share the list of sites.
#[derive(Clone)]
pub(crate) struct Rights {
    kind: Kind,
    known: Arc<RwLock<Known>>,
}

/// What a process is for. This stays the same.
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// Web sites.
    Web,
    /// Files of this computer that the user has opened.
    Files,
    /// The pages of the extension with this id.
    Extension(String),
}

/// What the browser has given to a process.
#[derive(Default)]
struct Known {
    /// The sites whose data the process may have. It keeps them until it ends.
    sites: HashSet<Host>,
    /// The sites of its sandboxed pages, which have an address there, but not the site's data.
    sandboxed_sites: HashSet<Host>,
    /// Who has started the loads of its pages.
    starters: HashMap<PipelineId, Starter>,
    /// What the constellation has asked it to load in frames, the oldest first.
    frame_loads: Vec<(BrowsingContextId, LoadData)>,
}

#[derive(Clone)]
struct Starter {
    origin: Option<ImmutableOrigin>,
    referrer: Option<ImmutableOrigin>,
    is_in_frame: bool,
}

/// A message from script, and the process that it is from.
pub(crate) type FromScript = (
    ScriptEventLoopId,
    (WebViewId, PipelineId, ScriptToConstellationMessage),
);

fn site(origin: &ImmutableOrigin) -> Option<Host> {
    match Site::from_origin(origin) {
        Site::Tuple { host, .. } => Some(host),
        Site::Opaque(_) => None,
    }
}

fn referrer_url(referrer: &Referrer) -> Option<&ServoUrl> {
    match referrer {
        Referrer::NoReferrer => None,
        Referrer::Client(url) | Referrer::ReferrerUrl(url) => Some(url),
    }
}

fn script_origin(load: &LoadData) -> Option<&ImmutableOrigin> {
    match &load.load_origin {
        LoadOrigin::Script(origin) => Some(origin.immutable()),
        LoadOrigin::Constellation | LoadOrigin::WebDriver => None,
    }
}

/// Whether a process loads what it was asked to. The rest of a load does not decide who gets what.
fn is_same_load(load: &LoadData, asked: &LoadData) -> bool {
    std::mem::discriminant(&load.load_origin) == std::mem::discriminant(&asked.load_origin) &&
        script_origin(load) == script_origin(asked) &&
        load.url == asked.url &&
        referrer_url(&load.referrer) == referrer_url(&asked.referrer) &&
        load.creator_pipeline_id == asked.creator_pipeline_id &&
        load.method == asked.method &&
        load.srcdoc == asked.srcdoc &&
        load.js_eval_result == asked.js_eval_result
}

impl fmt::Debug for Rights {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let known = self.known.read();
        write!(formatter, "{:?}", self.kind)?;
        for site in known.sites.iter().chain(&known.sandboxed_sites) {
            write!(formatter, " {site}")?;
        }
        Ok(())
    }
}

impl Rights {
    /// For a process that starts with this address. It has no sites yet.
    pub(crate) fn for_url(url: &ServoUrl) -> Self {
        let kind = match url.scheme() {
            "file" => Kind::Files,
            EXTENSION_SCHEME => Kind::Extension(url.host_str().unwrap_or_default().to_owned()),
            _ => Kind::Web,
        };
        Self {
            kind,
            known: Default::default(),
        }
    }

    /// The browser puts a page into the process. The constellation has chosen the process so that
    /// the page belongs there.
    pub(crate) fn add_page(&self, page: PipelineId, load: &LoadData) {
        let is_sandboxed = load
            .creation_sandboxing_flag_set
            .contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG);
        // These pages get the origin of the page that loads them.
        let is_blank = matches!(load.url.as_str(), "about:blank" | "about:srcdoc");
        let origin = match script_origin(load) {
            Some(origin) if is_blank => origin.clone(),
            _ => load.url.origin(),
        };
        let mut known = self.known.write();
        // The kind of the process says all about extensions and files.
        if matches!(&origin, ImmutableOrigin::Tuple(scheme, ..) if matches!(&**scheme, "http" | "https")) &&
            let Some(site) = site(&origin)
        {
            if is_sandboxed {
                known.sandboxed_sites.insert(site);
            } else {
                known.sites.insert(site);
            }
        }
        let starter = Starter {
            origin: script_origin(load).cloned(),
            referrer: referrer_url(&load.referrer).map(ServoUrl::origin),
            is_in_frame: load.parent_place.is_some(),
        };
        known.starters.insert(page, starter);
    }

    pub(crate) fn remove_page(&self, page: PipelineId) {
        self.known.write().starters.remove(&page);
    }

    /// The constellation is about to ask the process for this load in a frame.
    pub(crate) fn add_frame_load(&self, frame: BrowsingContextId, load: &LoadData) {
        let loads = &mut self.known.write().frame_loads;
        if loads.len() == MAX_FRAME_LOADS {
            loads.remove(0);
        }
        loads.push((frame, load.clone()));
    }

    /// Whether the constellation has asked for this load in a frame. It counts only once.
    fn take_frame_load(&self, frame: BrowsingContextId, load: &LoadData) -> bool {
        let loads = &mut self.known.write().frame_loads;
        let is_this = |(of, asked): &(_, _)| *of == frame && is_same_load(load, asked);
        let place = loads.iter().position(is_this);
        place.map(|place| loads.remove(place)).is_some()
    }

    fn is_extension(&self, host: Option<&str>) -> bool {
        matches!(&self.kind, Kind::Extension(id) if Some(&**id) == host)
    }

    /// Whether a page of this process can have this address.
    fn can_be_at(&self, url: &ServoUrl) -> bool {
        if !self.is_right_kind_for(url) {
            return false;
        }
        let origin = url.origin();
        self.can_have(&origin) ||
            site(&origin).is_some_and(|site| self.known.read().sandboxed_sites.contains(&site))
    }

    /// Whether the address is not that of a file or an extension from outside this process.
    fn is_right_kind_for(&self, url: &ServoUrl) -> bool {
        match url.scheme() {
            "file" => self.kind == Kind::Files,
            EXTENSION_SCHEME => self.is_extension(url.host_str()),
            _ => true,
        }
    }

    /// Whether a page of this process can have this origin. The origins of files are opaque, which
    /// means nothing to anyone else.
    pub(crate) fn can_have(&self, origin: &ImmutableOrigin) -> bool {
        match origin {
            ImmutableOrigin::Tuple(scheme, host, _) if scheme == EXTENSION_SCHEME => {
                self.is_extension(Some(&host.to_string()))
            },
            ImmutableOrigin::Tuple(scheme, ..) if scheme == "file" => self.kind == Kind::Files,
            ImmutableOrigin::Tuple(..) => {
                site(origin).is_some_and(|site| self.known.read().sites.contains(&site))
            },
            ImmutableOrigin::Opaque(_) => true,
        }
    }

    /// Whether the process may have the data of the site at this address, such as its cookies.
    fn owns(&self, url: &ServoUrl) -> bool {
        self.is_right_kind_for(url) && self.can_have(&url.origin())
    }

    /// Whether the process may load this. Extensions decide for themselves which of their files
    /// are for others, by the origin of the request.
    fn may_load(&self, url: &ServoUrl) -> bool {
        url.scheme() != "file" || self.kind == Kind::Files
    }

    fn may_refer(&self, referrer: &Referrer) -> bool {
        referrer_url(referrer).is_none_or(|url| self.can_be_at(url))
    }

    /// A process only has pages in tabs of its own sites that count as part of them.
    fn check_place(&self, place: &mut FramePlace) {
        place.is_foreign |= !self.can_have(&place.top);
    }

    fn check_request(&self, request: &mut RequestBuilder) -> bool {
        match &mut request.client {
            Some(client) => {
                if let Some(place) = &mut client.frame_place {
                    self.check_place(place);
                }
            },
            // Requests from nobody are the browser's own, and have the cookies of every site.
            None if matches!(request.origin, Origin::Client) => {
                request.origin = Origin::Origin(ImmutableOrigin::new_opaque());
            },
            None => {},
        }
        if request.mode == RequestMode::Navigate {
            return self.check_page_request(request);
        }
        let is_origin_right = |origin: &Origin| match origin {
            Origin::Client => true,
            Origin::Origin(origin) => self.can_have(origin),
        };
        let client = request.client.as_ref();
        // An imported module. A page that imports it cannot do more with this than with a referrer
        // that it leaves out: the origin is right.
        let is_import = request.method == Method::GET &&
            matches!(
                request.destination,
                Destination::Script | Destination::Json | Destination::Style | Destination::Text
            );
        let is_referrer_right = self.may_refer(&request.referrer) ||
            is_import &&
                referrer_url(&request.referrer)
                    .is_some_and(|url| self.is_right_kind_for(url));
        if !is_origin_right(&request.origin) ||
            !client.is_none_or(|client| is_origin_right(&client.origin)) ||
            !is_referrer_right
        {
            return false;
        }
        // The last one of the list counts, if there is a list.
        let mut urls = request.url_list.iter();
        if !self.may_load(&request.url) || !urls.all(|url| self.may_load(url)) {
            request.url_list.clear();
            *request.url = ServoUrl::parse("about:not-allowed").expect("this is an address");
        }
        true
    }

    /// Checks the request for a page itself, whose answer the process may read.
    fn check_page_request(&self, request: &mut RequestBuilder) -> bool {
        // Otherwise the network code would follow redirects to other sites by itself.
        request.redirect_mode = RedirectMode::Manual;
        // Not to be held any longer: what is asked below reads it again, which waits for ever if a
        // page is added or removed in between.
        let starter = request
            .pipeline_id
            .and_then(|page| self.known.read().starters.get(&page).cloned());
        let Some(starter) = starter else {
            return false;
        };
        // Both decide which cookies another site can have sent along.
        if starter.origin.is_some() {
            request.headers.remove("Sec-Fetch-Site");
        }
        if let Some(client) = &mut request.client {
            client.is_nested_browsing_context = starter.is_in_frame;
        }
        let is_origin_right = |origin: &Origin| match origin {
            Origin::Client => true,
            Origin::Origin(origin) => {
                starter.origin.as_ref() == Some(origin) || self.can_have(origin)
            },
        };
        let client = request.client.as_ref();
        let is_referrer_right = self.may_refer(&request.referrer) ||
            referrer_url(&request.referrer)
                .is_some_and(|url| starter.referrer.as_ref() == Some(&url.origin()));
        is_origin_right(&request.origin) &&
            client.is_none_or(|client| is_origin_right(&client.origin)) &&
            is_referrer_right &&
            self.can_be_at(&request.url) &&
            request.url_list.iter().all(|url| self.can_be_at(url))
    }

    fn check_resource_message(&self, message: &mut CoreResourceMsg) -> bool {
        match message {
            CoreResourceMsg::Fetch(request, _) => self.check_request(request),
            CoreResourceMsg::FetchRedirect(request, response, _) => {
                // Only pages do this, as the network code follows the redirects of others.
                let to = response.location_url.as_ref();
                request.mode == RequestMode::Navigate &&
                    self.check_request(request) &&
                    to.is_none_or(|to| to.as_ref().map_or(true, |to| self.can_be_at(to)))
            },
            CoreResourceMsg::GetCookieStringForUrl(url, _, source, place) |
            CoreResourceMsg::SetCookiesForUrl(url, _, source, place) |
            CoreResourceMsg::SetCookieForUrlAsync(_, url, _, source, place) => {
                self.check_place(place);
                // Scripts do not see or change the cookies that are only for the network.
                *source = CookieSource::NonHTTP;
                self.owns(url)
            },
            CoreResourceMsg::GetCookieDataForUrlAsync(_, url, _, place) |
            CoreResourceMsg::GetAllCookieDataForUrlAsync(_, url, _, place) |
            CoreResourceMsg::NewCookieListener(_, _, url, place) => {
                self.check_place(place);
                self.owns(url)
            },
            CoreResourceMsg::ToFileManager(message) => self.check_file_message(message),
            CoreResourceMsg::NetworkMediator(_, origin) => self.can_have(origin),
            CoreResourceMsg::Cancel(..) |
            CoreResourceMsg::RemoveCookieListener(..) |
            CoreResourceMsg::GetHistoryState(..) |
            CoreResourceMsg::SetHistoryState(..) |
            CoreResourceMsg::RemoveHistoryStates(..) |
            CoreResourceMsg::TotalSizeOfInFlightKeepAliveRecords(..) |
            CoreResourceMsg::RevokeTokenForFile(..) |
            CoreResourceMsg::RefreshTokenForFile(..) => true,
            // Everything else is for the browser itself, such as deleting cookies.
            _ => false,
        }
    }

    fn check_file_message(&self, message: &mut FileManagerThreadMsg) -> bool {
        match message {
            FileManagerThreadMsg::SelectFiles(_, request, _) => self.check_file_picker(request),
            FileManagerThreadMsg::ReadFile(_, _, origin) |
            FileManagerThreadMsg::PromoteMemory(_, _, _, origin) |
            FileManagerThreadMsg::AddSlicedURLEntry(_, _, _, origin) |
            FileManagerThreadMsg::DecRef(_, origin, _) |
            FileManagerThreadMsg::ActivateBlobURL(_, _, origin) |
            FileManagerThreadMsg::RevokeBlobURL(_, origin, _) => self.can_have(origin),
            FileManagerThreadMsg::GetTokenForFile(..) |
            FileManagerThreadMsg::RevokeTokenForFile(..) => true,
        }
    }

    fn check_file_picker(&self, request: &mut FilePickerRequest) -> bool {
        // Otherwise the page would get these files without asking the user.
        request.accept_current_paths_for_testing = false;
        request.current_paths.clear();
        self.can_have(&request.origin)
    }

    fn check_local_storage(&self, message: &WebStorageThreadMsg) -> bool {
        match message {
            WebStorageThreadMsg::Length(_, _, _, origin) |
            WebStorageThreadMsg::Key(_, _, _, origin, _) |
            WebStorageThreadMsg::Keys(_, _, _, origin) |
            WebStorageThreadMsg::GetItem(_, _, _, origin, _) |
            WebStorageThreadMsg::SetItem(_, _, _, origin, _, _) |
            WebStorageThreadMsg::RemoveItem(_, _, _, origin, _) |
            WebStorageThreadMsg::Clear(_, _, _, origin) => self.can_have(origin),
            WebStorageThreadMsg::Clone { .. } => true,
            WebStorageThreadMsg::ListOrigins(..) |
            WebStorageThreadMsg::ClearDataForSites(..) |
            WebStorageThreadMsg::Exit(_) |
            WebStorageThreadMsg::CollectMemoryReport(_) => false,
        }
    }

    fn check_database(&self, message: &IndexedDBThreadMsg) -> bool {
        match message {
            IndexedDBThreadMsg::Sync(operation) => match operation {
                SyncOperation::GetDatabases(_, origin) |
                SyncOperation::UpgradeVersion(_, origin, ..) |
                SyncOperation::GetObjectStore(_, origin, ..) |
                SyncOperation::Commit(_, origin, ..) |
                SyncOperation::Abort(_, origin, ..) |
                SyncOperation::UpgradeTransactionFinished { origin, .. } |
                SyncOperation::RequestHandled { origin, .. } |
                SyncOperation::CreateTransaction { origin, .. } |
                SyncOperation::TxnMaybeCommit { origin, .. } |
                SyncOperation::TransactionFinished { origin, .. } |
                SyncOperation::CloseDatabase(origin, ..) |
                SyncOperation::OpenDatabase(_, origin, ..) |
                SyncOperation::DeleteDatabase(_, origin, ..) |
                SyncOperation::Version(_, origin, ..) |
                SyncOperation::AbortPendingUpgrades { origin, .. } |
                SyncOperation::NotifyEndOfVersionChange { origin, .. } => self.can_have(origin),
                SyncOperation::Exit(_) => false,
            },
            IndexedDBThreadMsg::Async(origin, ..) |
            IndexedDBThreadMsg::AsyncSchemaOperation { origin, .. } => self.can_have(origin),
            IndexedDBThreadMsg::EngineTxnBatchComplete { .. } |
            IndexedDBThreadMsg::CollectMemoryReport(_) => false,
        }
    }

    fn check_client_storage(&self, message: &ClientStorageThreadMessage) -> bool {
        match message {
            ClientStorageThreadMessage::ObtainBottleMap { origin, .. } |
            ClientStorageThreadMessage::Persisted { origin, .. } |
            ClientStorageThreadMessage::Persist { origin, .. } |
            ClientStorageThreadMessage::Estimate { origin, .. } => self.can_have(origin),
            ClientStorageThreadMessage::CreateDatabase { .. } |
            ClientStorageThreadMessage::DeleteDatabase { .. } => true,
            ClientStorageThreadMessage::Exit(_) => false,
        }
    }

    fn check_caches(&self, message: &CacheStorageThreadMessage) -> bool {
        match message {
            CacheStorageThreadMessage::HasCache { origin, .. } |
            CacheStorageThreadMessage::OpenCache { origin, .. } |
            CacheStorageThreadMessage::Keys { origin, .. } |
            CacheStorageThreadMessage::DeleteCache { origin, .. } => self.can_have(origin),
            CacheStorageThreadMessage::Exit(_) => false,
        }
    }

    fn check_embedder_message(&self, message: &EmbedderMsg) -> bool {
        match message {
            // Scripts of extensions run in web pages too, but only an extension's own pages are at
            // its address.
            EmbedderMsg::WorldMessage(_, message, _) => {
                self.can_be_at(&ServoUrl::from_url(message.url.clone()))
            },
            EmbedderMsg::Passkey(_, origin, ..) => self.can_have(origin),
            EmbedderMsg::GetClipboardText(..) => {
                matches!(self.kind, Kind::Extension(_)) || was_there_input()
            },
            EmbedderMsg::OnDevtoolsStarted(..) | EmbedderMsg::RequestDevtoolsConnection(_) => false,
            _ => true,
        }
    }

    fn check_load(&self, load: &LoadData) -> bool {
        let is_origin_right = match &load.load_origin {
            LoadOrigin::Script(origin) => self.can_have(origin.immutable()),
            // Links that the user opens in a new tab look like this. But so does what the browser
            // opens, and that gives a page of an extension its full rights.
            LoadOrigin::Constellation | LoadOrigin::WebDriver => self.is_right_kind_for(&load.url),
        };
        // Pages made by a `javascript:` address stay at the one of the page before.
        let is_own_page = load.js_eval_result.is_none() || self.can_be_at(&load.url);
        is_origin_right && is_own_page && self.may_load(&load.url) && self.may_refer(&load.referrer)
    }

    fn check_script_message(&self, message: &ScriptToConstellationMessage) -> bool {
        use ScriptToConstellationMessage as Message;
        match message {
            Message::LoadUrl(load, ..) => self.check_load(load),
            Message::CreateAuxiliaryWebView(request) => self.check_load(&request.load_data),
            Message::ScriptNewIFrame(IFrameLoadInfoWithData { load_data, .. }) => {
                self.check_load(load_data)
            },
            Message::ScriptLoadedURLInIFrame(IFrameLoadInfoWithData {
                info, load_data, ..
            }) => {
                self.take_frame_load(info.browsing_context_id, load_data) ||
                    self.check_load(load_data)
            },
            Message::PostMessage { source_origin, .. } => self.can_have(source_origin),
            Message::NewBroadcastChannelRouter(_, _, origin) |
            Message::RemoveBroadcastChannelRouter(_, origin) |
            Message::NewBroadcastChannelNameInRouter(_, _, origin) |
            Message::RemoveBroadcastChannelNameInRouter(_, _, origin) => self.can_have(origin),
            Message::ScheduleBroadcast(_, message) => self.can_have(&message.origin),
            Message::SetFinalUrl(url) |
            Message::NavigatedToFragment(url, _) |
            Message::PushHistoryState(_, url) |
            Message::ReplaceHistoryState(_, url) => self.can_be_at(url),
            Message::BroadcastStorageEvent(_, url, ..) => self.owns(url),
            Message::ReportMemory(_) => false,
            // The process of a service worker has no checks yet.
            Message::ServiceWorkerAlgorithm(_) => pref!(dom_serviceworker_enabled),
            _ => true,
        }
    }

    fn check_paint_message(&self, message: &PaintMessage) -> bool {
        // The fonts of the computer come from the font service, by their paths.
        !matches!(
            message,
            PaintMessage::AddSystemFont(..) |
                PaintMessage::CollectMemoryReport(_) |
                PaintMessage::NewWebRenderFrameReady(..) |
                PaintMessage::SetFrameTreeForWebView(..)
        )
    }
}

/// Whether the message only asks how pages hang together. A process sends such questions in the
/// name of the page that it asks about, which can be in another process.
pub(crate) fn is_question(message: &ScriptToConstellationMessage) -> bool {
    use ScriptToConstellationMessage as Message;
    matches!(
        message,
        Message::GetTopForBrowsingContext(..) |
            Message::GetBrowsingContextInfo(..) |
            Message::GetChildBrowsingContextCount(..) |
            // Closes only what the page has opened.
            Message::CloseWindow(..) |
            Message::GetIsClosed(..) |
            Message::GetChildBrowsingContextId(..) |
            Message::GetDocumentOrigin(..) |
            Message::GetDocumentOriginDetails(..) |
            Message::IsCurrentlyFullyActive(..)
    )
}

fn refuse(rights: &Rights, what: &str) {
    warn!("A page process ({rights:?}) may not ask for this: {what}");
}

/// A sender for the process. What `check` lets through goes on to `to`.
fn checked<T>(
    to: GenericSender<T>,
    rights: &Rights,
    mut check: impl FnMut(&Rights, &mut T) -> bool + Send + 'static,
) -> GenericSender<T>
where
    T: for<'de> Deserialize<'de> + Serialize + Send + 'static,
{
    let (sender, receiver) = generic_channel::channel().expect("could not make a channel");
    let rights = rights.clone();
    receiver.route_to(move |message| match message {
        Ok(mut message) => {
            if check(&rights, &mut message) {
                _ = to.send(message);
            } else {
                refuse(&rights, std::any::type_name::<T>());
            }
        },
        Err(error) => warn!("Could not read a message of a page process: {error}"),
    });
    sender
}

pub(crate) fn resource_threads(threads: ResourceThreads, rights: &Rights) -> ResourceThreads {
    ResourceThreads::new(checked(
        threads.core_thread,
        rights,
        Rights::check_resource_message,
    ))
}

pub(crate) fn storage_threads(threads: StorageThreads, rights: &Rights) -> StorageThreads {
    let (client_storage, databases, local_storage, caches) = threads.into_parts();
    StorageThreads::new(
        checked(client_storage, rights, |rights, message| {
            rights.check_client_storage(message)
        }),
        checked(databases, rights, |rights, message| {
            rights.check_database(message)
        }),
        checked(local_storage, rights, |rights, message| {
            rights.check_local_storage(message)
        }),
        checked(caches, rights, |rights, message| {
            rights.check_caches(message)
        }),
    )
}

pub(crate) fn font_service(
    service: SystemFontServiceProxySender,
    rights: &Rights,
) -> SystemFontServiceProxySender {
    SystemFontServiceProxySender(checked(service.0, rights, |_, message| {
        !matches!(
            message,
            SystemFontServiceMessage::Exit(_) | SystemFontServiceMessage::CollectMemoryReport(_)
        )
    }))
}

/// These messages go straight to the constellation, without passing through another channel.
pub(crate) fn constellation(
    to: Sender<Result<FromScript, SendError>>,
    event_loop: ScriptEventLoopId,
    rights: &Rights,
) -> GenericSender<(WebViewId, PipelineId, ScriptToConstellationMessage)> {
    let (sender, receiver) = generic_channel::channel().expect("could not make a channel");
    let rights = rights.clone();
    receiver.route_to(
        move |message: Result<(_, _, ScriptToConstellationMessage), SendError>| {
            if let Ok((_, _, message)) = &message &&
                !rights.check_script_message(message)
            {
                return refuse(&rights, message.into());
            }
            _ = to.send(message.map(|message| (event_loop, message)));
        },
    );
    sender
}

pub(crate) fn embedder(
    to: Sender<EmbedderMsg>,
    waker: Box<dyn EventLoopWaker>,
    rights: &Rights,
) -> ScriptToEmbedderChan {
    let rights = rights.clone();
    ScriptToEmbedderChan::with_check(to, waker, move |message| {
        let is_allowed = rights.check_embedder_message(message);
        if !is_allowed {
            refuse(&rights, message.into());
        }
        is_allowed
    })
}

pub(crate) fn painter(to: &PaintProxy, rights: &Rights) -> CrossProcessPaintApi {
    let sender = to.sender.clone();
    let waker = to.event_loop_waker.clone_box();
    let rights = rights.clone();
    let callback = GenericCallback::new(move |message| {
        if let Ok(message) = &message &&
            !rights.check_paint_message(message)
        {
            return refuse(&rights, message.into());
        }
        _ = sender.send(message);
        waker.wake();
    });
    CrossProcessPaintApi::new(callback.expect("could not make a channel"))
}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
/// In milliseconds since `START`.
static LAST_INPUT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Call this when the user presses a key or a button of the mouse on a page.
pub(crate) fn note_input() {
    LAST_INPUT.store(START.elapsed().as_millis() as u64, Ordering::Relaxed);
}

fn was_there_input() -> bool {
    let input = Duration::from_millis(LAST_INPUT.load(Ordering::Relaxed));
    START
        .elapsed()
        .checked_sub(input)
        .is_some_and(|time| time < PASTE_TIME)
}

#[cfg(test)]
mod tests {
    use net_traits::blob_url_store::UrlWithBlobClaim;
    use net_traits::request::{InsecureRequestsPolicy, RequestClient};
    use servo_base::id::{
        PipelineNamespace, TEST_BROWSING_CONTEXT_ID, TEST_NAMESPACE, TEST_PIPELINE_ID,
    };
    use servo_url::MutableOrigin;
    // Has the list of domains.
    use servo_default_resources as _;

    use super::*;

    fn url(url: &str) -> ServoUrl {
        ServoUrl::parse(url).unwrap()
    }

    fn load(to: &str) -> LoadData {
        LoadData::new_for_new_unrelated_webview(url(to))
    }

    /// What a page at `from` loads.
    fn load_from(from: &str, to: &str) -> LoadData {
        let origin = MutableOrigin::new(url(from).origin()).snapshot();
        LoadData {
            load_origin: LoadOrigin::Script(origin),
            referrer: Referrer::ReferrerUrl(url(from)),
            ..load(to)
        }
    }

    /// A process that has just got this page.
    fn process(load: &LoadData) -> Rights {
        let rights = Rights::for_url(&load.url);
        rights.add_page(TEST_PIPELINE_ID, load);
        rights
    }

    fn process_at(address: &str) -> Rights {
        process(&load(address))
    }

    fn request(from: &str, to: &str) -> RequestBuilder {
        let to = UrlWithBlobClaim::from_url_without_having_claimed_blob(url(to));
        RequestBuilder::new(None, to, Referrer::Client(url(from))).origin(url(from).origin())
    }

    fn page_request(from: &str, to: &str) -> RequestBuilder {
        request(from, to)
            .mode(RequestMode::Navigate)
            .pipeline_id(Some(TEST_PIPELINE_ID))
    }

    #[test]
    fn processes_are_for_the_kind_of_their_first_address() {
        assert_eq!(process_at("https://a.com/").kind, Kind::Web);
        assert_eq!(process_at("about:blank").kind, Kind::Web);
        assert_eq!(process_at("file:///a.html").kind, Kind::Files);
        assert_eq!(
            process_at("chrome-extension://abc/a.html").kind,
            Kind::Extension("abc".into())
        );
    }

    #[test]
    fn processes_belong_to_their_sites() {
        let rights = process_at("https://www.a.com/");
        for own in [
            "https://a.com/x",
            "http://b.a.com:8000/",
            "about:blank",
            "data:text/html,a",
            "blob:https://a.com/0b5b6e8c-5f4e-4b7a-9b0e-0f3f7d1c2a11",
        ] {
            assert!(rights.can_be_at(&url(own)), "{own}");
            assert!(rights.owns(&url(own)), "{own}");
            assert!(rights.can_have(&url(own).origin()), "{own}");
        }
        for other in [
            "https://b.com/",
            "https://a.com.b.com/",
            "http://127.0.0.1/",
            "file:///a.html",
            "blob:https://b.com/0b5b6e8c-5f4e-4b7a-9b0e-0f3f7d1c2a11",
        ] {
            assert!(!rights.can_be_at(&url(other)), "{other}");
            assert!(!rights.owns(&url(other)), "{other}");
        }
        assert!(!rights.can_have(&url("https://b.com/").origin()));

        // Clones know of later sites.
        PipelineNamespace::install(TEST_NAMESPACE);
        let clone = rights.clone();
        rights.add_page(PipelineId::new(), &load("http://127.0.0.1:1/"));
        assert!(clone.owns(&url("http://127.0.0.1:2/")));
        assert!(!clone.owns(&url("http://localhost/")));
    }

    #[test]
    fn blank_pages_have_the_site_of_the_page_that_loads_them() {
        let rights = process(&load_from("https://a.com/", "about:blank"));
        assert!(rights.owns(&url("https://a.com/")));
        // Other pages do not: they come from a click on a link.
        let rights = process(&load_from("https://a.com/", "https://b.com/"));
        assert!(!rights.owns(&url("https://a.com/")));
    }

    #[test]
    fn sandboxed_pages_have_an_address_and_nothing_else() {
        let rights = process(&LoadData {
            creation_sandboxing_flag_set: SandboxingFlagSet::all(),
            ..load("https://a.com/")
        });
        assert!(rights.can_be_at(&url("https://a.com/")));
        assert!(!rights.owns(&url("https://a.com/")));
        assert!(!rights.can_have(&url("https://a.com/").origin()));
    }

    #[test]
    fn requests_name_the_site_of_the_process() {
        let rights = process_at("https://a.com/");
        let is_allowed = |mut request| rights.check_request(&mut request);
        assert!(is_allowed(request("https://a.com/", "https://b.com/")));
        assert!(!is_allowed(request("https://b.com/", "https://b.com/")));
        let client = RequestClient {
            preloaded_resources: Default::default(),
            policy_container: Default::default(),
            origin: Origin::Origin(url("https://b.com/").origin()),
            is_nested_browsing_context: false,
            insecure_requests_policy: InsecureRequestsPolicy::DoNotUpgrade,
            upgrade_insecure_navigations_set: Default::default(),
            has_trustworthy_ancestor_origin: false,
            network_partition_key: None,
            frame_place: None,
        };
        assert!(!is_allowed(
            request("https://a.com/", "https://b.com/").client(client)
        ));

        // Imported modules name the one that imports them.
        let import = RequestBuilder {
            referrer: Referrer::ReferrerUrl(url("https://b.com/a.js")),
            ..request("https://a.com/", "https://b.com/b.js")
        };
        assert!(!is_allowed(import.clone()));
        assert!(is_allowed(import.clone().destination(Destination::Script)));
        let post = import.destination(Destination::Script).method(Method::POST);
        assert!(!is_allowed(post));
    }

    /// Waits for ever if a check holds what the others need.
    #[test]
    fn checks_do_not_wait_for_each_other() {
        let rights = process_at("https://a.com/");
        let is_over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Ordering::Relaxed) {
                    rights.remove_page(PipelineId::new());
                }
            });
            for _ in 0..10_000 {
                let mut request = page_request("https://a.com/", "https://a.com/b");
                assert!(rights.check_request(&mut request));
            }
            is_over.store(true, Ordering::Relaxed);
        });
    }

    #[test]
    fn only_file_pages_load_files() {
        let file = "file:///C:/secret.txt";
        for address in ["https://a.com/", "chrome-extension://abc/a.html"] {
            let rights = process_at(address);
            assert!(!rights.may_load(&url(file)));
            assert!(rights.may_load(&url("https://b.com/")));

            let mut request = request(address, "https://b.com/");
            request.url_list = vec![UrlWithBlobClaim::from_url_without_having_claimed_blob(url(
                file,
            ))];
            assert!(rights.check_request(&mut request));
            assert!(request.url_list.is_empty());
            assert_eq!(request.url.as_str(), "about:not-allowed");
        }
        assert!(process_at("file:///C:/a.html").may_load(&url(file)));
    }

    #[test]
    fn pages_are_only_loaded_from_their_site() {
        let rights = process(&load_from("https://b.com/x", "https://a.com/"));
        let is_allowed = |mut request| rights.check_request(&mut request);
        // The browser knows that the user comes from there.
        assert!(is_allowed(page_request(
            "https://b.com/x",
            "https://a.com/"
        )));
        assert!(!is_allowed(page_request(
            "https://c.com/",
            "https://a.com/"
        )));
        assert!(!is_allowed(page_request(
            "https://a.com/",
            "https://b.com/"
        )));
        let mut other_page = page_request("https://b.com/x", "https://a.com/");
        other_page.pipeline_id = None;
        assert!(!is_allowed(other_page));
        let mut follows = page_request("https://a.com/", "https://a.com/");
        assert!(rights.check_request(&mut follows));
        assert!(follows.redirect_mode == RedirectMode::Manual);

        rights.remove_page(TEST_PIPELINE_ID);
        assert!(!is_allowed(page_request(
            "https://b.com/x",
            "https://a.com/"
        )));
    }

    #[test]
    fn nobody_can_pass_for_an_extension() {
        let page = url("chrome-extension://abc/a.html");
        for address in [
            "https://a.com/",
            "https://abc/",
            "file:///a.html",
            "chrome-extension://abd/a.html",
        ] {
            let rights = process_at(address);
            assert!(!rights.can_have(&page.origin()));
            assert!(!rights.can_be_at(&page));
            assert!(!rights.may_refer(&Referrer::Client(page.clone())));
        }
        let extension = process_at("chrome-extension://abc/a.html");
        assert!(extension.can_have(&page.origin()));
        assert!(extension.can_be_at(&page));
        assert!(!extension.can_have(&url("https://abc/").origin()));
    }

    #[test]
    fn pages_cannot_send_others_where_they_may_not_go() {
        let web = process_at("https://a.com/");
        assert!(web.check_load(&load("https://b.com/")));
        assert!(!web.check_load(&load("file:///C:/a.html")));
        assert!(!web.check_load(&load("chrome-extension://abc/a.html")));
        assert!(process_at("file:///C:/a.html").check_load(&load("file:///C:/a.html")));

        assert!(web.check_load(&load_from("https://a.com/", "https://b.com/")));
        assert!(!web.check_load(&load_from("https://c.com/", "https://b.com/")));
        let made_by_script = LoadData {
            js_eval_result: Some("<script>".into()),
            ..load_from("https://a.com/", "https://b.com/")
        };
        assert!(!web.check_load(&made_by_script));
    }

    #[test]
    fn frames_load_what_the_constellation_asks_for() {
        let rights = process_at("https://a.com/");
        let load = load_from("https://b.com/", "https://c.com/");
        rights.add_frame_load(TEST_BROWSING_CONTEXT_ID, &load);
        let other = load_from("https://b.com/", "https://d.com/");
        assert!(!rights.take_frame_load(TEST_BROWSING_CONTEXT_ID, &other));
        let with_page = LoadData {
            srcdoc: "<script>".into(),
            ..load.clone()
        };
        assert!(!rights.take_frame_load(TEST_BROWSING_CONTEXT_ID, &with_page));
        PipelineNamespace::install(TEST_NAMESPACE);
        assert!(!rights.take_frame_load(BrowsingContextId::new(), &load));
        assert!(rights.take_frame_load(TEST_BROWSING_CONTEXT_ID, &load));
        assert!(!rights.take_frame_load(TEST_BROWSING_CONTEXT_ID, &load));
    }

    #[test]
    fn the_browser_s_own_commands_are_refused() {
        let rights = process_at("https://a.com/");
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let mut message = CoreResourceMsg::ClearCache(Some(sender));
        assert!(!rights.check_resource_message(&mut message));
        let (sender, _receiver) = generic_channel::channel().unwrap();
        assert!(!rights.check_local_storage(&WebStorageThreadMsg::Exit(sender)));
    }

    #[test]
    fn scripts_only_see_their_own_cookies() {
        let rights = process_at("https://a.com/");
        let ask = |address| {
            let (sender, _receiver) = generic_channel::channel().unwrap();
            let place = FramePlace::of_page(&url("https://b.com/").origin(), None);
            CoreResourceMsg::GetCookieStringForUrl(url(address), sender, CookieSource::HTTP, place)
        };
        assert!(!rights.check_resource_message(&mut ask("https://b.com/")));
        let mut message = ask("https://a.com/");
        assert!(rights.check_resource_message(&mut message));
        let CoreResourceMsg::GetCookieStringForUrl(_, _, source, place) = message else {
            unreachable!()
        };
        // Not those for the network.
        assert!(matches!(source, CookieSource::NonHTTP));
        // It has said that it is in a tab of another site as if it were part of that.
        assert!(place.is_foreign);
    }
}
