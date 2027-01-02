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
//! A page in a frame gets no camera, microphone or screen unless the pages around it allow that
//! ([`Rights::may_capture`]).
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

use accesskit::TreeId;
use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use crossbeam_channel::Sender;
use embedder_traits::capture::CaptureWish;
use embedder_traits::extension_clipboard::clipboard_access;
use embedder_traits::frame_features::{FrameFeature, FrameFeatures};
use embedder_traits::remote_page_filter::WebViews;
use embedder_traits::user_contents::InheritedAddresses;
use embedder_traits::{
    ClipboardContents, EmbedderControlRequest, EmbedderMsg, EventLoopWaker, FilePickerRequest, GeolocationWatchId,
    PermissionFeature, ScriptToEmbedderChan,
};
use fonts_traits::{FontIdentifier, SystemFontServiceMessage, SystemFontServiceProxySender};
use http::Method;
use log::warn;
use net_traits::cookie_context::FramePlace;
use net_traits::filemanager_thread::FileManagerThreadMsg;
use net_traits::pub_domains::Site;
use net_traits::request::{
    Destination, Origin, RedirectMode, Referrer, RequestBuilder, RequestMode,
};
use net_traits::service_workers;
use net_traits::{CookieSource, CoreResourceMsg, ResourceThreads, doubted_sites};
use paint_api::{
    CrossProcessPaintApi, ImageUpdate, OwnKeys, PaintMessage, PaintProxy, PipelineExitSource,
    WebRenderExternalImageIdManager, WebRenderPipelineId,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, GenericCallback, GenericSender, GenericSharedMemory, SendError,
};
use servo_base::id::{
    BrowsingContextId, HistoryStateId, PipelineId, PipelineNamespaceId, PipelineNamespaceRequest,
    ScriptEventLoopId, TEST_WEBVIEW_ID, WebViewId,
};
use servo_config::pref;
use servo_constellation_traits::{
    IFrameLoadInfoWithData, LoadData, LoadOrigin, ProcessOwner, ScriptToConstellationMessage,
    StoredMachineCode,
};
use servo_url::origin::{BROWSER_SCHEME, EXTENSION_SCHEME};
use servo_url::{Host, ImmutableOrigin, ServoUrl};
use storage_traits::StorageThreads;
use storage_traits::cache_storage::{CacheAnswer, CacheError, CacheStorageThreadMessage};
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::{WebStorageThreadMsg, WebStorageType};

use crate::code_files::{self, Day, Owner};
use crate::code_store::{self, Place};

/// How long after a key or a click a page may read the clipboard.
const PASTE_TIME: Duration = Duration::from_secs(2);

/// How often a process may store its machine code. The engine does it less often.
const CODE_TIME: Duration = Duration::from_millis(500);

/// How many loads in frames are remembered while the process has not answered.
const MAX_FRAME_LOADS: usize = 64;

/// What a process may do. The browser decides that. Clones share the list of sites.
#[derive(Clone)]
pub(crate) struct Rights {
    kind: Kind,
    known: Arc<RwLock<Known>>,
    /// The webviews (tabs) this process has, or has had, a page in. Shared with every clone of
    /// these rights and with the process's event loop (which fills it through `note_webview` as
    /// pages are added). A page process may only act for a webview it owns — it must not name
    /// another tab, for example to read its clipboard or raise a dialog on it.
    webviews: WebViews,
    /// The images and fonts that it may change.
    keys: OwnKeys,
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
    /// The browser's own pages at this host, such as the settings.
    Browser(String),
}

/// What the browser has given to a process.
#[derive(Default)]
struct Known {
    /// The sites whose data the process may have. It keeps them until it ends.
    sites: HashSet<Host>,
    /// The sites of its sandboxed pages, which have an address there, but not the site's data.
    sandboxed_sites: HashSet<Host>,
    /// The sites of the tabs that its pages are in, if these are in frames.
    tab_sites: HashSet<Site>,
    /// Who has started the loads of its pages.
    starters: HashMap<PipelineId, Starter>,
    /// All pages that the browser has ever put here, with their tabs, and whether they still are.
    /// The painter hears of some only after their end.
    pages: HashMap<PipelineId, (WebViewId, bool)>,
    /// The pages that the process makes for frames have names of this kind. It may draw them before
    /// the browser knows of them.
    namespace: Option<PipelineNamespaceId>,
    /// All kinds of names that its threads have got to make names with, which are counted up.
    namespaces: HashSet<PipelineNamespaceId>,
    /// What pages have left with entries of the history, of other processes, that the browser has
    /// told this one about. A tab can come back to an entry in another process.
    history_states: HashSet<HistoryStateId>,
    /// Those of them that are in another process.
    pages_elsewhere: HashSet<PipelineId>,
    /// The service workers that run here. They have ids like pages.
    workers: HashSet<PipelineId>,
    /// What the constellation has asked it to load in frames, the oldest first.
    frame_loads: Vec<(BrowsingContextId, LoadData)>,
    code: Code,
    /// The tabs where the user has let go of files over a page of the process, which has not asked
    /// for them yet.
    drops: HashSet<WebViewId>,
    /// The tabs where the user has pasted into a page of the process.
    pastes: HashMap<WebViewId, Paste>,
    /// When its pages have begun to write to the clipboard, the oldest first, as long as nothing
    /// was written.
    clipboard_writes: Vec<(WebViewId, Instant)>,
}

/// How many writes to the clipboard a process can have begun.
const MOST_CLIPBOARD_WRITES: usize = 16;

/// What a process may still ask for after the user has pasted into one of its pages.
struct Paste {
    at: Instant,
    /// Whether the process may still look at the picture or files of this paste (the look includes
    /// the picture).
    can_look: bool,
    /// Whether it may still take the files. It opens only once the process has looked, so a process
    /// cannot skip the look and reach files left from an earlier paste.
    can_have_files: bool,
    /// Whether it may still have the HTML.
    can_have_html: bool,
}

/// What a process has to do with the machine code of the site ([`crate::code_store`]).
#[derive(Default)]
struct Code {
    /// Whether it had a page that must not get any code, nor leave any: one that others on the
    /// network can have changed, or one without a site.
    is_barred: bool,
    /// Whether it asked for some, which it can do once: each answer is a copy.
    has_asked: bool,
    /// Whether it got some.
    is_given: bool,
    /// When it stored some last.
    stored: Option<Instant>,
    /// Whether it had a page that must leave nothing on the disk ([`crate::code_files`]), which asks
    /// for more than the above: one without encryption, or in a frame of another site, where it could
    /// tell from how fast its scripts are what the user did there.
    is_fleeting: bool,
    /// [`code_files::epoch`] when the process began.
    epoch: u64,
    began: Option<Instant>,
    /// The line that all its code belongs to: that of the code it got, or its own.
    line: Option<Day>,
}

#[derive(Clone)]
struct Starter {
    origin: Option<ImmutableOrigin>,
    referrer: Option<ImmutableOrigin>,
    is_in_frame: bool,
    webview: WebViewId,
    /// What the pages around it allow, if there are any.
    features: Option<FrameFeatures>,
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

/// The site, if it is one of the web.
fn web_site(origin: &ImmutableOrigin) -> Option<Host> {
    match origin {
        ImmutableOrigin::Tuple(scheme, ..) if matches!(&**scheme, "http" | "https") => site(origin),
        _ => None,
    }
}

/// The origin that a page has or would have, whether it is sandboxed, which keeps it from having
/// one, and whether it is a page without an address of its own.
fn place_of(load: &LoadData) -> (ImmutableOrigin, bool, bool) {
    let is_sandboxed = load
        .creation_sandboxing_flag_set
        .contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG);
    // These pages get the origin of the page that loads them.
    let is_blank = matches!(load.url.as_str(), "about:blank" | "about:srcdoc");
    let origin = match script_origin(load) {
        Some(origin) if is_blank => origin.clone(),
        _ => load.url.origin(),
    };
    (origin, is_sandboxed, is_blank)
}

/// Whether nobody on the network can have changed a page of this origin.
fn is_untouched(origin: &ImmutableOrigin) -> bool {
    match origin {
        ImmutableOrigin::Tuple(scheme, ..) if scheme == "https" => true,
        ImmutableOrigin::Tuple(scheme, host, _) if scheme == "http" => match host {
            Host::Ipv4(address) => address.is_loopback(),
            Host::Ipv6(address) => address.is_loopback(),
            Host::Domain(_) => false,
        },
        _ => false,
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
            BROWSER_SCHEME => Kind::Browser(url.host_str().unwrap_or_default().to_owned()),
            _ => Kind::Web,
        };
        Self {
            kind,
            known: Arc::new(RwLock::new(Known {
                code: Code {
                    epoch: code_files::epoch(),
                    began: Some(Instant::now()),
                    ..Default::default()
                },
                ..Default::default()
            })),
            webviews: WebViews::default(),
            keys: OwnKeys::default(),
        }
    }

    /// Whose pages the process has, for the user.
    pub(crate) fn owner(&self) -> ProcessOwner {
        match &self.kind {
            Kind::Extension(id) => ProcessOwner::Extension(id.clone()),
            Kind::Files => ProcessOwner::Files,
            Kind::Browser(_) => ProcessOwner::Browser,
            Kind::Web => {
                let known = self.known.read();
                // There is never more than one, see `has_room_for`.
                let site = known.sites.iter().chain(&known.sandboxed_sites).next();
                site.map_or(ProcessOwner::Nobody, |site| ProcessOwner::Site(site.to_string()))
            },
        }
    }

    pub(crate) fn is_same_kind(&self, other: &Self) -> bool {
        self.kind == other.kind
    }

    /// Record that this process has a page in `webview`. The event loop calls this as it adds a
    /// page, before the process is told to spawn the pipeline, so by the time the process can
    /// send any message naming a webview, its own webviews are already here.
    pub(crate) fn note_webview(&self, webview: WebViewId) {
        self.webviews.add(webview);
    }

    pub(crate) fn note_drop(&self, webview: WebViewId) {
        self.known.write().drops.insert(webview);
    }

    pub(crate) fn note_paste(&self, webview: WebViewId) {
        let paste = Paste {
            at: Instant::now(),
            can_look: true,
            // Opened only by the look below, so files left from an earlier paste cannot be taken
            // without looking at this one first.
            can_have_files: false,
            can_have_html: true,
        };
        self.known.write().pastes.insert(webview, paste);
    }

    /// Whether the user has just pasted into a page of this process, and it has not asked for this
    /// yet. `part` is what it asks for.
    fn take_paste(&self, webview: WebViewId, part: impl FnOnce(&mut Paste) -> &mut bool) -> bool {
        let mut known = self.known.write();
        known.pastes.retain(|_, paste| paste.at.elapsed() < PASTE_TIME);
        (known.pastes.get_mut(&webview)).is_some_and(|paste| std::mem::take(part(paste)))
    }

    /// Whether the process may look at the picture or files the user just pasted into a page of
    /// it, once. Looking is also what opens taking the files, so the picker (which hands over the
    /// paths) can only follow a look at the same paste.
    fn take_look(&self, webview: WebViewId) -> bool {
        let mut known = self.known.write();
        known.pastes.retain(|_, paste| paste.at.elapsed() < PASTE_TIME);
        (known.pastes.get_mut(&webview)).is_some_and(|paste| {
            let looked = std::mem::take(&mut paste.can_look);
            if looked {
                paste.can_have_files = true;
            }
            looked
        })
    }

    /// A page may begin to write to the clipboard. What it writes can take a while.
    fn begin_clipboard_write(&self, webview: WebViewId) {
        let mut known = self.known.write();
        if known.clipboard_writes.len() == MOST_CLIPBOARD_WRITES {
            known.clipboard_writes.remove(0);
        }
        known.clipboard_writes.push((webview, Instant::now()));
    }

    /// Whether a page has begun to write to the clipboard not long ago. Each time counts once.
    fn end_clipboard_write(&self, webview: WebViewId) -> bool {
        // The page has stopped to wait by then, see `Clipboard::Write` in script.
        let most = ClipboardContents::TIME + Duration::from_secs(5);
        let writes = &mut self.known.write().clipboard_writes;
        writes.retain(|(_, begun)| begun.elapsed() < most);
        let place = writes.iter().position(|(tab, _)| *tab == webview);
        place.is_some_and(|place| {
            writes.remove(place);
            true
        })
    }

    /// Whether this process may write to the clipboard now: just after input in this webview, or
    /// with the permission `clipboardWrite`.
    fn can_write_clipboard(&self, webview: WebViewId) -> bool {
        self.has_webview(webview) &&
            (was_there_input(webview, write_time()) ||
                match &self.kind {
                    Kind::Extension(id) => clipboard_access(id).can_write,
                    Kind::Web | Kind::Files => false,
                    // The reader shows pictures of strangers.
                    Kind::Browser(page) => page != "reader",
                })
    }

    /// Whether this process has, or has had, a page in `webview`.
    fn has_webview(&self, webview: WebViewId) -> bool {
        self.webviews.contains(webview)
    }

    /// Whether this page can go into the process without giving it the data of another site than it
    /// has. A process that has no site yet can take any page.
    pub(crate) fn has_room_for(&self, load: &LoadData) -> bool {
        let (origin, is_sandboxed, _) = place_of(load);
        let Some(site) = web_site(&origin) else {
            return true;
        };
        let known = self.known.read();
        // A sandboxed page has nothing of its site, and does not get in with one that does.
        let (same, others) = match is_sandboxed {
            true => (&known.sandboxed_sites, &known.sites),
            false => (&known.sites, &known.sandboxed_sites),
        };
        others.is_empty() && same.iter().all(|known| *known == site)
    }

    /// The browser puts a page into the process. The constellation has chosen the process so that
    /// the page belongs there.
    pub(crate) fn add_page(&self, page: PipelineId, webview: WebViewId, load: &LoadData) {
        let (origin, is_sandboxed, is_blank) = place_of(load);
        let mut known = self.known.write();
        // An empty page that nobody made runs no scripts.
        let is_empty = is_blank && script_origin(load).is_none();
        known.code.is_barred |= is_sandboxed || !is_empty && !is_untouched(&origin);
        let is_encrypted = matches!(&origin, ImmutableOrigin::Tuple(scheme, ..) if matches!(&**scheme, "https" | EXTENSION_SCHEME));
        let is_foreign = (load.parent_place.as_ref())
            .is_some_and(|parent| FramePlace::of_page(&origin, Some(parent)).is_foreign);
        known.code.is_fleeting |= is_sandboxed || is_foreign || !is_empty && !is_encrypted;
        // The kind of the process says all about extensions and files.
        if let Some(site) = web_site(&origin) {
            if is_sandboxed {
                known.sandboxed_sites.insert(site);
            } else {
                known.sites.insert(site);
            }
        }
        if let Some(place) = &load.parent_place {
            known.tab_sites.insert(Site::from_origin(&place.top));
        }
        let starter = Starter {
            origin: script_origin(load).cloned(),
            referrer: referrer_url(&load.referrer).map(ServoUrl::origin),
            is_in_frame: load.parent_place.is_some(),
            webview,
            features: load.frame_features.clone(),
        };
        known.starters.insert(page, starter);
        drop(known);
        self.note_page(page, webview);
    }

    /// Also for pages that the process has made itself.
    pub(crate) fn note_page(&self, page: PipelineId, webview: WebViewId) {
        let mut known = self.known.write();
        known.pages.insert(page, (webview, true));
        known.pages_elsewhere.remove(&page);
    }

    /// Call this before the process hears anything.
    pub(crate) fn set_namespace(&self, namespace: PipelineNamespaceId) {
        let mut known = self.known.write();
        known.namespace = Some(namespace);
        known.namespaces.insert(namespace);
    }

    /// Whether a name of this kind is one that the process has made.
    fn is_own_name(&self, namespace: PipelineNamespaceId) -> bool {
        self.known.read().namespaces.contains(&namespace)
    }

    /// Call this before the process hears of them from the browser.
    pub(crate) fn note_history_states<'a>(&self, states: impl IntoIterator<Item = &'a HistoryStateId>) {
        let mut known = self.known.write();
        for state in states {
            if !known.namespaces.contains(&state.namespace_id) {
                known.history_states.insert(*state);
            }
        }
    }

    fn has_history_state(&self, state: &HistoryStateId) -> bool {
        let known = self.known.read();
        known.namespaces.contains(&state.namespace_id) || known.history_states.contains(state)
    }

    /// The page of a frame in a page here goes to another process.
    pub(crate) fn note_page_elsewhere(&self, page: PipelineId) {
        self.known.write().pages_elsewhere.insert(page);
    }

    /// Whether the process could have made this page for a frame.
    fn has_made(&self, page: PipelineId) -> bool {
        self.known.read().namespace == Some(page.namespace_id)
    }

    /// Whether the painter may hear of this page from the process.
    fn is_drawn_here(&self, page: PipelineId) -> bool {
        let known = self.known.read();
        known.pages.contains_key(&page) ||
            known.namespace == Some(page.namespace_id) && !known.pages_elsewhere.contains(&page)
    }

    fn may_draw(&self, webview: WebViewId, page: PipelineId) -> bool {
        self.has_webview(webview) && self.is_drawn_here(page)
    }

    /// The same for a page as WebRender names it.
    fn may_draw_named(&self, webview: WebViewId, page: WebRenderPipelineId) -> bool {
        // No page has the number 0.
        page.1 != 0 && self.may_draw(webview, page.into())
    }

    /// Whether the process has a page in the tab now.
    fn is_in(&self, webview: WebViewId) -> bool {
        let known = self.known.read();
        known.pages.values().any(|(its, is_there)| *its == webview && *is_there)
    }

    /// For the pages of private windows: see [`Self::code_site`].
    pub(crate) fn store_no_code(&self) {
        self.known.write().code.is_barred = true;
    }

    /// The site whose machine code the process may have and leave. One that had pages of a second
    /// site, or any that are not to be trusted with it, gets nothing for the rest of its time.
    fn code_site(&self) -> Option<Host> {
        let known = self.known.read();
        let mut sites = known.sites.iter();
        let site = sites.next().filter(|_| sites.next().is_none())?;
        let is_barred = known.code.is_barred ||
            !known.sandboxed_sites.is_empty() ||
            doubted_sites::has(site);
        (self.kind == Kind::Web && !is_barred).then(|| site.clone())
    }

    /// Where its code is in memory.
    fn code_place(&self) -> Option<Place> {
        let site = self.code_site()?;
        Some(Place { site, is_fleeting: self.known.read().code.is_fleeting })
    }

    /// Whose code on the disk the process may have and leave. All its pages were from this site, and
    /// so were the tabs they were in.
    fn owner_of_lasting_code(&self) -> Option<Owner> {
        if !code_files::is_on() {
            return None;
        }
        let site = self.code_site()?;
        let known = self.known.read();
        let is_allowed = !known.code.is_fleeting &&
            known.code.epoch == code_files::epoch() &&
            !code_store::is_distrusted(&site);
        is_allowed.then(|| Owner::Site(site.to_string()))
    }

    fn store_code(&self, code: &[u8], lasting: Option<&[u8]>, cost: u64) {
        let place = self.code_place();
        let owner = lasting.and_then(|_| self.owner_of_lasting_code());
        if place.is_none() && owner.is_none() {
            return;
        }
        let known = &mut self.known.write().code;
        let (stored, epoch) = (&mut known.stored, known.epoch);
        let line = *known.line.get_or_insert_with(Day::today);
        // What a process says is believed only so far: the cost decides what stays when there is no room.
        let most = known.began.map_or(0, |began| began.elapsed().as_micros() as u64);
        let cost = cost.min(most);
        if stored.is_none_or(|stored| stored.elapsed() >= CODE_TIME) {
            if let (Some(owner), Some(lasting)) = (owner, lasting) {
                code_files::put(&owner, lasting, line, cost, epoch);
            }
            if let Some(place) = place {
                code_store::put(place, code, line, epoch);
            }
            *stored = Some(Instant::now());
        }
    }

    /// Whether the process asks for code for the first time. It gets none after that.
    fn may_ask_for_code(&self) -> bool {
        !std::mem::replace(&mut self.known.write().code.has_asked, true)
    }

    /// Reads files, so call it where nothing else waits, and once: see [`Self::may_ask_for_code`].
    fn stored_code(&self) -> StoredMachineCode {
        let mut answer = StoredMachineCode {
            counts: code_files::counts(),
            ..Default::default()
        };
        let owner = self.owner_of_lasting_code();
        answer.lasts = owner.is_some();
        answer.is_choosy = code_files::is_choosy();
        let place = self.code_place();
        let code = (place.as_ref().and_then(code_store::get))
            .or_else(|| code_files::get(owner.as_ref()?));
        // There may have been a page of another site while the file was read.
        if self.code_place() == place && self.owner_of_lasting_code() == owner && let Some((code, line)) = code {
            let known = &mut self.known.write().code;
            known.is_given = true;
            // Also if it has stored some of its own before.
            known.line = Some(line);
            answer.code = Some(GenericSharedMemory::from_bytes(&code));
        }
        answer
    }

    /// The process has crashed.
    pub(crate) fn note_crash(&self) {
        let known = self.known.read();
        if known.code.is_given {
            known.sites.iter().cloned().for_each(code_store::distrust);
            if let Kind::Extension(id) = &self.kind {
                code_files::distrust(&Owner::Extension(id.clone()));
            }
        }
    }

    pub(crate) fn add_worker(&self, worker: PipelineId) {
        self.known.write().workers.insert(worker);
    }

    /// For a process that has no page, only a service worker of this origin in this place.
    pub(crate) fn add_site_of_worker(&self, origin: &ImmutableOrigin, place: &FramePlace) {
        let mut known = self.known.write();
        known.code.is_barred = true;
        known.sites.extend(web_site(origin));
        if place.is_foreign {
            known.tab_sites.insert(Site::from_origin(&place.top));
        }
    }

    pub(crate) fn remove_worker(&self, worker: PipelineId) {
        self.known.write().workers.remove(&worker);
    }

    pub(crate) fn remove_page(&self, page: PipelineId) {
        let mut known = self.known.write();
        known.starters.remove(&page);
        if let Some((_, is_there)) = known.pages.get_mut(&page) {
            *is_there = false;
        }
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

    /// Whether this process is for the browser's own page at this host. Each of them has a process
    /// of its own: the reader shows pictures from the web, and has no business in the settings.
    fn is_browser_page(&self, host: Option<&str>) -> bool {
        matches!(&self.kind, Kind::Browser(page) if Some(&**page) == host)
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

    /// Whether a page of this process, with an address such as `about:blank` or `data:`, can have
    /// been made by a page at this address.
    fn can_come_from(&self, url: &ServoUrl) -> bool {
        self.can_be_at(url) ||
            self.is_right_kind_for(url) && {
                let origin = url.origin();
                let known = self.known.read();
                let mut starters = known.starters.values();
                starters.any(|starter| starter.origin.as_ref() == Some(&origin))
            }
    }

    /// Whether the address is not that of a file, an extension or the browser from outside this
    /// process.
    fn is_right_kind_for(&self, url: &ServoUrl) -> bool {
        match url.scheme() {
            "file" => self.kind == Kind::Files,
            EXTENSION_SCHEME => self.is_extension(url.host_str()),
            BROWSER_SCHEME => self.is_browser_page(url.host_str()),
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
            ImmutableOrigin::Tuple(scheme, host, _) if scheme == BROWSER_SCHEME => {
                self.is_browser_page(Some(&host.to_string()))
            },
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
        match url.scheme() {
            "file" => self.kind == Kind::Files,
            BROWSER_SCHEME => self.is_browser_page(url.host_str()),
            _ => true,
        }
    }

    fn may_refer(&self, referrer: &Referrer) -> bool {
        referrer_url(referrer).is_none_or(|url| self.can_be_at(url))
    }

    /// A process only has pages in tabs of its own sites that count as part of them. Those that it
    /// has in no tab of the site at all count for nobody: the place decides which cookies a request
    /// has, and whose files in the cache it finds.
    fn check_place(&self, place: &mut FramePlace) {
        if self.can_have(&place.top) {
            return;
        }
        place.is_foreign = true;
        let site = Site::from_origin(&place.top);
        if !self.known.read().tab_sites.contains(&site) {
            place.top = ImmutableOrigin::new_opaque();
        }
    }

    fn check_request(&self, request: &mut RequestBuilder) -> bool {
        // Otherwise a page could get around extensions that block something.
        request.is_browsers_own = false;
        // The browser asks the user for this tab, and tells its own pages apart by it. Service
        // workers are in none, and name one that does not exist.
        request.target_webview_id = request
            .target_webview_id
            .filter(|tab| *tab == TEST_WEBVIEW_ID || self.has_webview(*tab));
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
        // What these send while a page ends is counted for the page.
        request.keep_alive &= request.pipeline_id.is_some();
        if request.keep_alive && !request.pipeline_id.is_some_and(|page| self.is_from_here(page)) {
            return false;
        }
        // A service worker answers requests by the page that they are from, and the stored scripts
        // of a worker are only for itself.
        if let Some(page) = request.pipeline_id &&
            !self.has_page(page) &&
            (service_workers::running(page).is_some() || service_workers::controller(page).is_some())
        {
            return false;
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
        // Only a whole tab may go from an encrypted page to one that is not.
        if starter.is_in_frame && request.destination == Destination::Document {
            request.destination = Destination::IFrame;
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
            CoreResourceMsg::GetCookieStringForUrl(url, _, source, place, _) |
            CoreResourceMsg::SetCookiesForUrl(url, _, source, place, _) |
            CoreResourceMsg::SetCookieForUrlAsync(_, url, _, source, place) => {
                self.check_place(place);
                // Scripts do not see or change the cookies that are only for the network.
                *source = CookieSource::NonHTTP;
                self.owns(url)
            },
            // The name decides who gets the answer.
            CoreResourceMsg::GetCookieDataForUrlAsync(store, url, _, place) |
            CoreResourceMsg::GetAllCookieDataForUrlAsync(store, url, _, place) |
            CoreResourceMsg::NewCookieListener(store, _, url, place) => {
                self.check_place(place);
                self.is_own_name(store.namespace_id) && self.owns(url)
            },
            CoreResourceMsg::RemoveCookieListener(store) => self.is_own_name(store.namespace_id),
            CoreResourceMsg::ToFileManager(message) => self.check_file_message(message),
            CoreResourceMsg::LeaveLink(webview, ..) | CoreResourceMsg::GiveUpPrepared(webview) => {
                self.has_webview(*webview)
            },
            CoreResourceMsg::GetHistoryState(state, _) | CoreResourceMsg::SetHistoryState(state, _) => {
                self.has_history_state(state)
            },
            CoreResourceMsg::RemoveHistoryStates(states) => {
                states.retain(|state| self.has_history_state(state));
                !states.is_empty()
            },
            CoreResourceMsg::TotalSizeOfInFlightKeepAliveRecords(page, _) => self.is_from_here(*page),
            CoreResourceMsg::Cancel(..) => true,
            // Everything else is for the browser itself, such as deleting cookies. Tokens for files
            // have channels of their own.
            _ => false,
        }
    }

    fn check_file_message(&self, message: &mut FileManagerThreadMsg) -> bool {
        match message {
            FileManagerThreadMsg::SelectFiles(control, request, _) => {
                self.check_file_picker(control.webview_id, request)
            },
            FileManagerThreadMsg::ReadFile(_, _, origin) |
            FileManagerThreadMsg::PromoteMemory(_, _, _, origin) |
            FileManagerThreadMsg::AddSlicedURLEntry(_, _, _, _, origin) |
            FileManagerThreadMsg::DecRef(_, origin, _) |
            FileManagerThreadMsg::HoldForNavigation(_, origin) |
            FileManagerThreadMsg::ActivateBlobURL(_, _, origin) |
            FileManagerThreadMsg::RevokeBlobURL(_, origin, _) => self.can_have(origin),
            FileManagerThreadMsg::GetTokenForFile(..) |
            FileManagerThreadMsg::RevokeTokenForFile(..) => true,
        }
    }

    fn check_file_picker(&self, webview: WebViewId, request: &mut FilePickerRequest) -> bool {
        // Otherwise the page would get these files without asking the user.
        request.accept_current_paths_for_testing = false;
        request.current_paths.clear();
        // The files that were dropped are for the page that they were dropped on, once.
        if request.is_drop && !self.known.write().drops.remove(&webview) {
            return false;
        }
        if request.is_paste && !self.take_paste(webview, |paste| &mut paste.can_have_files) {
            return false;
        }
        self.has_webview(webview) && self.can_have(&request.origin)
    }

    fn check_local_storage(&self, message: &WebStorageThreadMsg) -> bool {
        match message {
            WebStorageThreadMsg::Length(_, kind, webview, origin) |
            WebStorageThreadMsg::Key(_, kind, webview, origin, _) |
            WebStorageThreadMsg::Keys(_, kind, webview, origin) |
            WebStorageThreadMsg::GetItem(_, kind, webview, origin, _) |
            WebStorageThreadMsg::SetItem(_, kind, webview, origin, _, _) |
            WebStorageThreadMsg::RemoveItem(_, kind, webview, origin, _) |
            WebStorageThreadMsg::Clear(_, kind, webview, origin) => {
                // That of a session belongs to a tab.
                self.can_have(origin) &&
                    (*kind == WebStorageType::Local || self.has_webview(*webview))
            },
            // For a window that a page has opened.
            WebStorageThreadMsg::Clone { src, dest, .. } => {
                self.has_webview(*src) && self.has_webview(*dest)
            },
            WebStorageThreadMsg::ListOrigins(..) |
            WebStorageThreadMsg::ClearDataForSites(..) |
            WebStorageThreadMsg::Forget(..) |
            WebStorageThreadMsg::Prepared(..) |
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
                SyncOperation::ProcessEnded(_) |
                SyncOperation::Forget(..) |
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
            ClientStorageThreadMessage::Persisted { origin, .. } |
            ClientStorageThreadMessage::Persist { origin, .. } |
            ClientStorageThreadMessage::Estimate { origin, .. } => self.can_have(origin),
            // Only the browser itself and its managers of databases and caches use these.
            ClientStorageThreadMessage::ObtainBottleMap { .. } |
            ClientStorageThreadMessage::CreateDatabase { .. } |
            ClientStorageThreadMessage::DeleteDatabase { .. } |
            ClientStorageThreadMessage::FindDatabase { .. } |
            ClientStorageThreadMessage::ForgetCaches(..) |
            ClientStorageThreadMessage::ListOrigins(_) |
            ClientStorageThreadMessage::Forget(..) |
            ClientStorageThreadMessage::Exit(_) => false,
        }
    }

    fn check_caches(&self, message: &mut CacheStorageThreadMessage) -> bool {
        match message {
            CacheStorageThreadMessage::Operation {
                origin,
                place,
                client,
                number,
                callback,
                ..
            } => {
                self.check_place(place);
                let is_right = self.can_have(origin) && self.has_page(*client);
                if !is_right {
                    // It can also be a page that has just been closed, with a worker that waits.
                    let _ = callback.send(CacheAnswer {
                        number: *number,
                        result: Err(CacheError::Failed),
                    });
                }
                is_right
            },
            CacheStorageThreadMessage::ClientGone(_) |
            CacheStorageThreadMessage::Forget(..) |
            CacheStorageThreadMessage::Exit(_) => false,
        }
    }

    /// Whether the pages around its pages in this tab let one of this origin have that. Its process
    /// asks itself first, so a page that is still itself never gets here in vain.
    fn may_capture(
        &self,
        webview: WebViewId,
        origin: &ImmutableOrigin,
        wish: &CaptureWish,
    ) -> bool {
        self.may_use(
            webview,
            origin,
            &match wish {
                CaptureWish::Devices { audio, video } => [
                    audio.as_ref().map(|_| FrameFeature::Microphone),
                    video.as_ref().map(|_| FrameFeature::Camera),
                ],
                CaptureWish::Screen(_) => [Some(FrameFeature::DisplayCapture), None],
            },
        )
    }

    /// Whether the pages around one of this origin let it use all of these.
    fn may_use(
        &self,
        webview: WebViewId,
        origin: &ImmutableOrigin,
        wanted: &[Option<FrameFeature>],
    ) -> bool {
        let known = self.known.read();
        let mut pages = known.starters.values().filter(|page| page.webview == webview);
        pages.any(|page| {
            (page.features.as_ref()).is_none_or(|features| {
                wanted.iter().flatten().all(|feature| features.allow(*feature, origin))
            })
        })
    }

    /// Whether the pages around one of its pages in this tab let it have the full screen.
    fn may_fill_screen(&self, webview: WebViewId) -> bool {
        let features: Vec<_> = (self.known.read().starters.values())
            .filter(|page| page.webview == webview)
            .map(|page| page.features.clone())
            .collect();
        features.iter().any(|features| {
            features.as_ref().is_none_or(|features| {
                features.may_allow(FrameFeature::Fullscreen, |origin| self.can_have(origin))
            })
        })
    }

    /// Whether this is one of the process's own pages or service workers. Dedicated workers have the
    /// id of their page.
    fn has_page(&self, page: PipelineId) -> bool {
        let known = self.known.read();
        known.starters.contains_key(&page) || known.workers.contains(&page)
    }

    /// The same, also for a page that the browser does not know yet, or no longer.
    fn is_from_here(&self, page: PipelineId) -> bool {
        self.is_drawn_here(page) || self.has_page(page)
    }

    fn check_embedder_message(&self, message: &EmbedderMsg) -> bool {
        use EmbedderMsg::*;
        match message {
            // Scripts of extensions run in web pages too, but only an extension's own pages are at
            // its address. The message must also be for one of this process's own tabs, and name one
            // of its own pages, as that page gets what extensions send.
            WorldMessage(webview, message, _) => {
                self.may_draw(*webview, message.document.0) &&
                    self.can_be_at(&ServoUrl::from_url(message.url.clone())) &&
                    (message.site == message.url ||
                        InheritedAddresses::are_for(&message.url) &&
                            self.can_come_from(&ServoUrl::from_url(message.site.clone())))
            },
            Capture(webview, origin, wish, _) => {
                self.has_webview(*webview) &&
                    self.can_have(origin) &&
                    self.may_capture(*webview, origin, wish)
            },
            CaptureDevices(webview, origin, _) |
            WatchCaptureDevices(webview, origin, _) |
            CapturePermission(webview, origin, ..) |
            OpenCalls(webview, origin, ..) |
            SitePermission(Some(webview), origin, ..) |
            Passkey(webview, origin, ..) => self.has_webview(*webview) && self.can_have(origin),
            // That of a service worker, which belongs to no tab.
            SitePermission(None, origin, ..) => self.can_have(origin),
            RequestPermission(webview, origin, feature, _) => {
                let feature = matches!(feature, PermissionFeature::Geolocation)
                    .then_some(FrameFeature::Geolocation);
                self.has_webview(*webview) &&
                    self.can_have(origin) &&
                    self.may_use(*webview, origin, &[feature])
            },
            RequestGeolocationPosition(webview, origin, ..) |
            StartGeolocationWatch(GeolocationWatchId { webview_id: webview, .. }, origin, ..) => {
                self.has_webview(*webview) &&
                    self.can_have(origin) &&
                    self.may_use(*webview, origin, &[Some(FrameFeature::Geolocation)])
            },
            StopGeolocationWatch(watch) => self.has_webview(watch.webview_id),
            // A page process may read the clipboard only just after input in the very webview it
            // names, and only one of its own. An extension with `clipboardRead` may read it at any
            // time.
            GetClipboardText(webview, ..) => {
                self.has_webview(*webview) &&
                    (was_there_input(*webview, PASTE_TIME) ||
                        matches!(&self.kind, Kind::Extension(id) if clipboard_access(id).can_read))
            },
            SetClipboardText(webview, ..) | ClearClipboard(webview) => {
                self.can_write_clipboard(*webview)
            },
            BeginClipboardWrite(webview) => {
                let is_allowed = self.can_write_clipboard(*webview);
                if is_allowed {
                    self.begin_clipboard_write(*webview);
                }
                is_allowed
            },
            SetClipboard(webview, contents, _) => {
                self.has_webview(*webview) &&
                    self.end_clipboard_write(*webview) &&
                    contents.is_fine()
            },
            GetClipboardAccess(webview, extension, _) => {
                self.has_webview(*webview) &&
                    matches!(&self.kind, Kind::Extension(id) if id == extension)
            },
            // Pictures and files are only for the page that the user pastes into, once. This also
            // goes for the pages of extensions.
            GetClipboardFiles(webview, ..) => {
                self.has_webview(*webview) && self.take_look(*webview)
            },
            // Text with formats can hold more than the user sees, such as the addresses of links. So it
            // also is only for the page that they paste into, once.
            GetClipboardHtml(webview, ..) => {
                self.has_webview(*webview) &&
                    self.take_paste(*webview, |paste| &mut paste.can_have_html)
            },
            CheckSpelling(webview, words, _) => {
                self.has_webview(*webview) && embedder_traits::spelling::may_ask(words)
            },
            // Extensions forget that page then.
            WorldDocumentClosed(webview, document) => self.may_draw(*webview, document.0),
            // All of these name a webview and either act on that tab (clipboard, dialogs, window
            // geometry, print, cursor, favicon, fullscreen), ask the user something as that
            // tab (permission, geolocation, bluetooth, passkey), or report for it. A page process
            // may only send them for a tab it owns, never another tab's — the event loop records a
            // process's webview before the process is told about the pipeline, so its own always
            // pass here.
            Status(webview, ..) |
            LinkToPrepare(webview, ..) |
            MoveTo(webview, ..) |
            ResizeTo(webview, ..) |
            ShowSimpleDialog(webview, ..) |
            AllowProtocolHandlerRequest(webview, ..) |
            AllowUnload(webview, ..) |
            CancelPasskey(webview) |
            HasOwnPasskeyDevice(webview, ..) |
            Print(webview) |
            ProtectedMedia(webview, _) |
            SmallWindow(webview, ..) |
            SetCursor(webview, ..) |
            SetFavicon(webview, ..) |
            GetWindowRect(webview, ..) |
            GetScreenMetrics(webview, ..) |
            NotifyLoadStatusChanged(webview, ..) |
            GetSelectedBluetoothDevice(webview, ..) |
            PromptPermission(webview, ..) |
            InputEventsHandled(webview, ..) => self.has_webview(*webview),
            #[cfg(feature = "gamepad")]
            PlayGamepadHapticEffect(webview, ..) | StopGamepadHapticEffect(webview, ..) => {
                self.has_webview(*webview)
            },
            // Files are asked for where they are read, see `check_file_picker`.
            ShowEmbedderControl(_, _, EmbedderControlRequest::FilePicker { .. }) => false,
            ShowEmbedderControl(control, ..) | HideEmbedderControl(control) => {
                self.has_webview(control.webview_id) && self.is_drawn_here(control.pipeline_id)
            },
            // Its pages can always leave the full screen. They only get it if one of them may have it.
            NotifyFullscreenStateChanged(webview, is_full) => {
                self.has_webview(*webview) && (!is_full || self.may_fill_screen(*webview))
            },
            // Each page describes only itself.
            AccessibilityTreeUpdate(webview, update, _) => {
                let known = self.known.read();
                let mut pages = known.starters.keys();
                self.has_webview(*webview) &&
                    pages.any(|page| TreeId::from(*page) == update.tree_id)
            },
            // The webview is optional here; bind it to one of the process's own when present.
            ShowConsoleApiMessage(webview, ..) => webview.is_none_or(|webview| self.has_webview(webview)),
            // The constellation speaks for service workers.
            ShowNotification(webview, notification) => {
                webview.is_some_and(|webview| self.has_webview(webview)) &&
                    matches!(notification.origin, ImmutableOrigin::Tuple(..)) &&
                    self.can_have(&notification.origin)
            },
            CloseNotification(webview, _) => {
                webview.is_some_and(|webview| self.has_webview(webview))
            },
            FocusWebView(webview, is_for_worker) => !is_for_worker && self.has_webview(*webview),
            OpenWindowForWorker(..) | Push(..) => false,
            // The constellation tells titles, as it knows which page a tab shows.
            ChangePageTitle(..) | OnDevtoolsStarted(..) | RequestDevtoolsConnection(_) => false,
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
            Message::LoadUrl(load, ..) | Message::NavigateWindow(_, load, ..) => {
                self.check_load(load)
            },
            Message::CreateAuxiliaryWebView(request) => self.check_load(&request.load_data),
            Message::ScriptNewIFrame(IFrameLoadInfoWithData { info, load_data, .. }) => {
                let frame = info.browsing_context_id.namespace_id;
                frame == info.new_pipeline_id.namespace_id &&
                    self.has_made(info.new_pipeline_id) &&
                    self.check_load(load_data)
            },
            Message::ScriptLoadedURLInIFrame(IFrameLoadInfoWithData {
                info, load_data, ..
            }) => {
                self.has_made(info.new_pipeline_id) &&
                    (self.take_frame_load(info.browsing_context_id, load_data) ||
                        self.check_load(load_data))
            },
            Message::PostMessage { source_origin, .. } => self.can_have(source_origin),
            // `frame-ancestors` of the pages in its frames goes by it.
            Message::DocumentOriginDetails(origin, _) => self.can_have(origin.immutable()),
            Message::WebLocks(origin, ..) => self.can_have(origin),
            // Each thread has one of these for its channels. Under the name of another's, the process
            // would get what is for that one.
            Message::NewBroadcastChannelRouter(router, _, origin) |
            Message::RemoveBroadcastChannelRouter(router, origin) |
            Message::NewBroadcastChannelNameInRouter(router, _, origin) |
            Message::RemoveBroadcastChannelNameInRouter(router, _, origin) => {
                self.is_own_name(router.namespace_id) && self.can_have(origin)
            },
            Message::ScheduleBroadcast(router, message) => {
                self.is_own_name(router.namespace_id) && self.can_have(&message.origin)
            },
            Message::NewMessagePortRouter(router, _) |
            Message::RemoveMessagePortRouter(router) |
            Message::CompleteMessagePortTransfer(router, _) |
            Message::MessagePortTransferResult(Some(router), ..) => {
                self.is_own_name(router.namespace_id)
            },
            Message::NewMessagePort(router, port) => {
                self.is_own_name(router.namespace_id) && self.is_own_name(port.namespace_id)
            },
            // Only for tests of the engine and the page about memory. It reaches all processes.
            Message::TriggerGarbageCollection => {
                matches!(self.kind, Kind::Browser(_)) || pref!(expose_servointernals_globally)
            },
            Message::SetFinalUrl(url) => self.can_be_at(url),
            Message::NavigatedToFragment(state, url, ..) |
            Message::PushHistoryState(state, url, ..) |
            Message::ReplaceHistoryState(state, url, ..) => {
                // What the browser says about the entry later names this again.
                self.has_history_state(state) && self.can_be_at(url)
            },
            Message::BroadcastStorageEvent(_, url, ..) => self.owns(url),
            Message::ReportMemory(_) => false,
            // The constellation goes by the place of the page itself, so that of the message does
            // not matter.
            Message::ServiceWorker(origin, ..) => {
                pref!(dom_serviceworker_enabled) && self.can_have(origin)
            },
            // What else names a page, tab, frame or port is up to the constellation: see
            // `names_own_pages` there, which a new message of that kind needs a line in.
            _ => true,
        }
    }

    /// A process may only change what its own pages show. The painter does not know who asks. Takes
    /// out of the message what is about others.
    fn check_paint_message(
        &self,
        message: &mut PaintMessage,
        images: &WebRenderExternalImageIdManager,
    ) -> bool {
        use PaintMessage::*;
        let keys = &self.keys;
        match message {
            PainterNote(note) => self.is_drawn_here(note.page()),
            PipelineExited(webview, page, source) => {
                *source == PipelineExitSource::Script && self.may_draw(*webview, *page)
            },
            SendInitialTransaction(webview, page) => self.may_draw_named(*webview, *page),
            ScrollNodeByDelta(webview, page, _, node) => {
                node.1 == *page && self.may_draw_named(*webview, *page)
            },
            SendDisplayList {
                webview_id,
                display_list_info,
                ..
            } => {
                let page = display_list_info.pipeline_id;
                let mut nodes = display_list_info.scroll_tree.nodes.iter();
                self.may_draw_named(*webview_id, page) &&
                    nodes.all(|node| node.external_id().is_none_or(|id| id.1 == page))
            },
            UpdateEpoch {
                webview_id: webview,
                pipeline_id: page,
                ..
            } |
            VisibleAreaReport(webview, page, _) |
            DelayNewFrameForCanvas(webview, page, ..) => self.may_draw(*webview, *page),
            GenerateFrame(webviews) => {
                webviews.retain(|webview| self.has_webview(*webview));
                !webviews.is_empty()
            },
            ScrollViewportByDelta(webview, _) | Viewport(webview, _) => self.is_in(*webview),

            // The painter notes whose the names are before the process gets them.
            GenerateImageKey(.., whose) |
            GenerateWebGLImageKey(.., whose) |
            GenerateImageKeys(.., whose) => {
                *whose = Some(keys.clone());
                true
            },
            // These go to the page. That of another process must not use names of this one.
            GenerateImageKeysForPipeline(webview, page, whose) => {
                *whose = Some(keys.clone());
                self.may_draw(*webview, *page)
            },
            TakeOverImage(key, proof) => {
                if images.is_proof(key, *proof) {
                    keys.add(key.0, key.1);
                }
                // The painter need not know.
                true
            },
            UpdateImages(_, updates) => {
                let count = updates.len();
                updates.retain(|update| match update {
                    ImageUpdate::AddImage(key, ..) |
                    ImageUpdate::AddSnapshot(key) |
                    ImageUpdate::DeleteImage(key) |
                    ImageUpdate::DeleteSnapshot(key) |
                    ImageUpdate::UpdateImage(key, ..) |
                    ImageUpdate::UpdateImageForAnimation(key, _) => keys.has_image(key),
                    ImageUpdate::Redraw => true,
                });
                if updates.len() < count {
                    refuse(self, "an image of somebody else");
                }
                !updates.is_empty()
            },

            AddFont(_, font, ..) => keys.has(font.0, font.1),
            // Those of the computer need not be added. They come from the font service.
            AddFontInstance(_, instance, font, ..) => {
                keys.has(instance.0, instance.1) && keys.has(font.0, font.1)
            },
            RemoveFonts(_, fonts, instances) => {
                fonts.retain(|font| keys.has(font.0, font.1));
                instances.retain(|instance| keys.has(instance.0, instance.1));
                true
            },

            // What only the browser says. The fonts of the computer come from the font service, by
            // their paths, and so do the names for others.
            AddSystemFont(..) |
            ChangeRunningAnimationsState(..) |
            CollectMemoryReport(_) |
            DrawingProcessEnded(..) |
            GenerateFontKeys(..) |
            NewWebRenderFrameReady(..) |
            ScreenshotReadinessReponse(..) |
            SetFrameTreeForWebView(..) |
            SetThrottled(..) => false,
        }
    }

    fn check_font_message(&self, message: &mut SystemFontServiceMessage) -> bool {
        use SystemFontServiceMessage::*;
        match message {
            Exit(_) | CollectMemoryReport(_) => false,
            // Those that pages load are not here.
            GetFontInstance(_, font, ..) => matches!(font, FontIdentifier::Local(_)),
            GetFontKey(_, answer) => {
                self.note_answer(answer, |keys, font| keys.add(font.0, font.1))
            },
            GetFontInstanceKey(_, answer) => {
                self.note_answer(answer, |keys, font| keys.add(font.0, font.1))
            },
            GetFontKeysBatch(.., answer) => {
                self.note_answer(answer, |keys, (fonts, instances)| {
                    fonts.iter().for_each(|font| keys.add(font.0, font.1));
                    instances.iter().for_each(|font| keys.add(font.0, font.1));
                })
            },
            GetFontTemplates(..) |
            GetFontTemplatesBatch(..) |
            GetFontData(..) |
            GetFontWithCharacter(..) |
            PrefetchFontKeys(_) |
            Ping => true,
        }
    }

    /// The process gets the answer only when `note` has seen it. Pages ask for many fonts at once,
    /// so this is rare.
    fn note_answer<T>(
        &self,
        answer: &mut GenericSender<T>,
        note: impl Fn(&OwnKeys, &T) + Send + 'static,
    ) -> bool
    where
        T: for<'de> Deserialize<'de> + Serialize + Send + 'static,
    {
        let Some((sender, receiver)) = generic_channel::channel() else {
            return false;
        };
        let to = std::mem::replace(answer, sender);
        let keys = self.keys.clone();
        receiver.route_to(move |message| {
            if let Ok(message) = message {
                note(&keys, &message);
                _ = to.send(message);
            }
        });
        true
    }

    /// The same for a kind of names, of which each worker asks for one.
    fn note_namespace(&self, PipelineNamespaceRequest(answer): &mut PipelineNamespaceRequest) -> bool {
        let rights = self.clone();
        self.note_answer(answer, move |_, namespace| {
            rights.known.write().namespaces.insert(*namespace);
        })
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

/// Whether a message does something to the tab that it names. It must come from a page of that tab
/// then: one that the constellation doesn't know may be a worker, or is gone.
pub(crate) fn is_about_tab(message: &ScriptToConstellationMessage) -> bool {
    use ScriptToConstellationMessage as Message;
    matches!(
        message,
        Message::CloseWindow(..) |
            Message::DiscardTopLevelBrowsingContext |
            Message::IFrameSizes(..) |
            Message::MediaSessionEvent(..) |
            Message::RefuseFocusOfFrame(..) |
            Message::RespondToScreenshotReadinessRequest(..) |
            Message::TraverseHistory(..)
    )
}

/// Answers such a question as if the page were not there, as the process waits for an answer.
pub(crate) fn answer_nothing(question: ScriptToConstellationMessage) {
    use ScriptToConstellationMessage as Message;
    match question {
        Message::GetTopForBrowsingContext(_, answer) => drop(answer.send(None)),
        Message::GetBrowsingContextInfo(_, answer) => drop(answer.send(None)),
        Message::GetChildBrowsingContextCount(_, answer) => drop(answer.send(0)),
        Message::GetChildBrowsingContextId(_, _, answer) => drop(answer.send(None)),
        Message::GetIsClosed(_, answer) => drop(answer.send(true)),
        Message::IsCurrentlyFullyActive(_, answer) => drop(answer.send(false)),
        // Who asks for an origin hears that the channel is closed.
        _ => {},
    }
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

/// Tells the databases when a page process has ended, also if it crashed: the channel from it
/// closes then, and with it goes what checks its messages.
struct DatabaseUser {
    id: u64,
    databases: GenericSender<IndexedDBThreadMsg>,
}

impl DatabaseUser {
    fn new(databases: GenericSender<IndexedDBThreadMsg>) -> Self {
        // 0 is the browser itself.
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            databases,
        }
    }
}

impl Drop for DatabaseUser {
    fn drop(&mut self) {
        // This fails when the browser ends.
        _ = self
            .databases
            .send(IndexedDBThreadMsg::Sync(SyncOperation::ProcessEnded(
                self.id,
            )));
    }
}

pub(crate) fn storage_threads(threads: StorageThreads, rights: &Rights) -> StorageThreads {
    let (client_storage, databases, local_storage, caches) = threads.into_parts();
    let process = DatabaseUser::new(databases.clone());
    StorageThreads::new(
        checked(client_storage, rights, |rights, message| {
            rights.check_client_storage(message)
        }),
        checked(databases, rights, move |rights, message| {
            // Without this the closure would take the number alone, and not say when it goes.
            let process = &process;
            if let IndexedDBThreadMsg::Sync(SyncOperation::OpenDatabase(.., from)) = message {
                *from = process.id;
            }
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
    SystemFontServiceProxySender(checked(service.0, rights, |rights, message| {
        rights.check_font_message(message)
    }))
}

pub(crate) fn namespaces(
    to: GenericSender<PipelineNamespaceRequest>,
    rights: &Rights,
) -> GenericSender<PipelineNamespaceRequest> {
    checked(to, rights, |rights, request| rights.note_namespace(request))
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
            match &message {
                Ok((_, _, ScriptToConstellationMessage::StoreMachineCode(code))) => {
                    return rights.store_code(&code.all, code.lasting.as_deref(), code.cost);
                },
                Ok((_, _, ScriptToConstellationMessage::GetMachineCode(answer))) => {
                    // Before there is a thread for it: a process could have us start any number.
                    if !rights.may_ask_for_code() {
                        _ = answer.send(Default::default());
                        return;
                    }
                    let (rights, answer) = (rights.clone(), answer.clone());
                    let give = move || _ = answer.send(rights.stored_code());
                    // Other messages of page processes come over the same thread. Without this one
                    // the process gets no answer, which it takes for nothing.
                    if code_files::is_on() {
                        _ = std::thread::Builder::new().name("Kept machine code".into()).spawn(give);
                    } else {
                        give();
                    }
                    return;
                },
                Ok((webview, _, message @ ScriptToConstellationMessage::InputEventsHandled(_)))
                    if !rights.has_webview(*webview) =>
                {
                    return refuse(&rights, message.into());
                },
                Ok((_, _, message)) if !rights.check_script_message(message) => {
                    return refuse(&rights, message.into());
                },
                _ => {},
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
            // The page waits for it.
            if let EmbedderMsg::GetClipboardText(_, answer) = message {
                _ = answer.send(Err("not allowed".into()));
            }
            refuse(&rights, message.into());
        }
        is_allowed
    })
}

pub(crate) fn painter(
    to: &PaintProxy,
    images: &WebRenderExternalImageIdManager,
    rights: &Rights,
) -> CrossProcessPaintApi {
    let images = images.clone();
    let sender = to.sender.clone();
    let waker = to.event_loop_waker.clone_box();
    let rights = rights.clone();
    let callback = GenericCallback::new(move |mut message| {
        if let Ok(message) = &mut message &&
            !rights.check_paint_message(message, &images)
        {
            return refuse(&rights, (&*message).into());
        }
        _ = sender.send(message);
        waker.wake();
    });
    CrossProcessPaintApi::new(callback.expect("could not make a channel"))
}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
/// When the user last pressed a key or mouse button on each webview, in milliseconds since
/// `START`. Keyed by webview so that input in one tab cannot authorize a clipboard read for
/// another: a page process may read the clipboard only just after input in the very webview the
/// request names, never by borrowing an unrelated page's interaction.
static LAST_INPUT: LazyLock<RwLock<HashMap<WebViewId, u64>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Call this when the user presses a key or a button of the mouse on a page of `webview`.
pub(crate) fn note_input(webview: WebViewId) {
    LAST_INPUT
        .write()
        .insert(webview, START.elapsed().as_millis() as u64);
}

/// Call this when `webview` is gone, so its last-input time does not linger (webview ids are not
/// reused, but there is no reason to keep the entry).
pub(crate) fn forget_input(webview: WebViewId) {
    LAST_INPUT.write().remove(&webview);
}

/// How long input counts for a page, as in `Window::has_transient_activation` of script.
fn activation_time() -> Duration {
    Duration::from_millis(pref!(dom_transient_activation_duration_ms).max(0) as u64)
}

/// How long after input a page may write to the clipboard. A bit longer than input counts for pages,
/// so that nothing is lost on the way here.
fn write_time() -> Duration {
    activation_time() + Duration::from_secs(1)
}

/// Whether the user has just done something in this webview, in any of its frames.
pub fn is_active(webview: WebViewId) -> bool {
    was_there_input(webview, activation_time())
}

/// Whether there was input in this webview, not longer ago than this.
fn was_there_input(webview: WebViewId, time: Duration) -> bool {
    let Some(input) = LAST_INPUT.read().get(&webview).copied() else {
        return false;
    };
    let input = Duration::from_millis(input);
    START
        .elapsed()
        .checked_sub(input)
        .is_some_and(|passed| passed < time)
}

#[cfg(test)]
mod tests {
    use embedder_traits::{
        ClipboardPicture, EmbedderControlId, PipelineRect, TooltipRequest, WorldDocumentId, WorldMessage,
    };
    use embedder_traits::extension_clipboard::{ClipboardAccess, set_clipboard_access};
    use embedder_traits::painter_notes::PainterNote;
    use embedder_traits::frame_features::DeclaredFeatures;
    use net_traits::blob_url_store::UrlWithBlobClaim;
    use net_traits::request::{InsecureRequestsPolicy, RequestClient};
    use paint_api::display_list::{AxesScrollSensitivity, PaintDisplayListInfo, ScrollType};
    use paint_api::{Drawer, SerializableDisplayListPayload};
    use servo_base::cross_process_instant::CrossProcessInstant;
    use servo_base::id::{
        BroadcastChannelRouterId, CookieStoreId, Index, MessagePortId, MessagePortRouterId,
        PainterId, PipelineNamespace, PipelineNamespaceId, TEST_BROWSING_CONTEXT_ID,
        TEST_NAMESPACE, TEST_PIPELINE_ID,
    };
    use servo_url::MutableOrigin;
    // Has the list of domains.
    use servo_default_resources as _;
    use storage_traits::cache_storage::CacheOperation;
    use webrender_api::{ExternalScrollId, FontInstanceKey, FontKey, IdNamespace, ImageKey};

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
        rights.add_page(TEST_PIPELINE_ID, TEST_WEBVIEW_ID, load);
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
    fn pages_do_not_ask_for_the_browser() {
        let rights = process_at("https://www.a.com/");
        let mut request = request("https://www.a.com/", "https://www.a.com/x.js");
        request.is_browsers_own = true;
        assert!(rights.check_request(&mut request));
        assert!(!request.is_browsers_own);
    }

    /// Only then the network code knows that it may not go to an address without encryption.
    #[test]
    fn pages_in_frames_are_loaded_for_frames() {
        let asked = |load| {
            let mut request =
                page_request("https://a.com/", "https://a.com/").destination(Destination::Document);
            assert!(process(&load).check_request(&mut request));
            request.destination
        };
        let mut load = load("https://a.com/");
        assert_eq!(asked(load.clone()), Destination::Document);
        load.parent_place = Some(FramePlace::of_page(&url("https://b.com/").origin(), None));
        assert_eq!(asked(load), Destination::IFrame);
    }

    #[test]
    fn requests_are_for_their_own_tab() {
        let rights = process_at("https://www.a.com/");
        PipelineNamespace::install(PipelineNamespaceId(80));
        let [own, other] = [(); 2].map(|()| WebViewId::new(PainterId::next()));
        rights.note_webview(own);
        for (tab, expected) in [(own, Some(own)), (other, None)] {
            let mut request = request("https://www.a.com/", "https://www.a.com/x.js");
            request.target_webview_id = Some(tab);
            assert!(rights.check_request(&mut request));
            assert_eq!(request.target_webview_id, expected);
        }
    }

    #[test]
    fn requests_of_service_workers_are_their_own() {
        let rights = process_at("https://www.a.com/");
        PipelineNamespace::install(PipelineNamespaceId(79));
        let worker = PipelineId::new();
        let origin = url("https://www.a.com/").origin();
        let place = FramePlace::of_page(&origin, None);
        service_workers::set_running(
            worker,
            service_workers::Running {
                origin,
                place,
                scripts: Default::default(),
                may_be_cached: false,
                is_from_internet: true,
            },
        );
        let asks = || {
            let mut request =
                request("https://www.a.com/", "https://www.a.com/x.js").pipeline_id(Some(worker));
            rights.check_request(&mut request)
        };
        // Even one of the same site cannot get at the stored scripts of another process's worker.
        assert!(!asks());
        rights.add_worker(worker);
        assert!(asks() && rights.has_page(worker));
        rights.remove_worker(worker);
        assert!(!asks());
        service_workers::forget(worker);
        assert!(asks());
    }

    #[test]
    fn caches_are_for_the_page_that_asks() {
        let rights = process_at("https://www.a.com/");
        let check = |from: &str, tab: &str, client: PipelineId| {
            let origin = url(from).origin();
            let tab = FramePlace::of_page(&url(tab).origin(), None);
            let (sender, answers) = std::sync::mpsc::channel();
            let mut message = CacheStorageThreadMessage::Operation {
                place: FramePlace::of_page(&origin, Some(&tab)),
                origin,
                client,
                number: 3,
                operation: CacheOperation::CacheNames,
                callback: GenericCallback::new_in_process(move |answer| {
                    let _ = sender.send(answer);
                }),
            };
            let is_right = rights.check_caches(&mut message);
            // Nobody has to wait for ever.
            assert_eq!(is_right, answers.try_recv().is_err());
            let CacheStorageThreadMessage::Operation { place, .. } = message else {
                unreachable!()
            };
            (is_right, place.top)
        };
        let page = TEST_PIPELINE_ID;
        assert!(check("https://www.a.com/", "https://a.com/", page).0);
        assert!(!check("https://b.com/", "https://b.com/", page).0);
        PipelineNamespace::install(PipelineNamespaceId(78));
        assert!(!check("https://www.a.com/", "https://a.com/", PipelineId::new()).0);
        // It has no page in a tab of this one, so the place counts for nobody.
        let (is_right, top) = check("https://www.a.com/", "https://b.com/", page);
        assert!(is_right && matches!(top, ImmutableOrigin::Opaque(_)));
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
    fn own_pages_are_apart() {
        let reader = process_at("sanderling://reader/?https://a.com/");
        assert!(reader.can_be_at(&url("sanderling://reader/page.js")));
        assert!(reader.may_load(&url("sanderling://reader/_ask?1")));
        assert!(reader.may_load(&url("https://a.com/bird.png")));
        let settings = url("sanderling://settings/_ask?1");
        assert!(!reader.can_be_at(&settings) && !reader.may_load(&settings));
        assert!(!reader.can_have(&settings.origin()));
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
        rights.add_page(PipelineId::new(), TEST_WEBVIEW_ID, &load("http://127.0.0.1:1/"));
        assert!(clone.owns(&url("http://127.0.0.1:2/")));
        assert!(!clone.owns(&url("http://localhost/")));
    }

    #[test]
    fn two_sites_never_share_a_process() {
        let sandboxed = |address: &str| {
            let mut load = load(address);
            load.creation_sandboxing_flag_set =
                SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG;
            load
        };
        let rights = process_at("https://www.a.com/");
        for own in ["https://a.com/x", "http://b.a.com:8000/", "about:blank"] {
            assert!(rights.has_room_for(&load(own)), "{own}");
        }
        assert!(rights.has_room_for(&load_from("https://a.com/", "about:srcdoc")));
        assert!(!rights.has_room_for(&load("https://b.com/")));
        assert!(!rights.has_room_for(&load_from("https://b.com/", "about:blank")));
        assert!(!rights.has_room_for(&sandboxed("https://a.com/")));
        assert!(process_at("about:blank").has_room_for(&load("https://b.com/")));
        let rights = process(&sandboxed("https://a.com/"));
        assert!(!rights.has_room_for(&load("https://a.com/")));
        assert!(!rights.has_room_for(&sandboxed("https://b.com/")));
    }

    #[test]
    fn only_a_process_of_one_site_gets_its_machine_code() {
        PipelineNamespace::install(TEST_NAMESPACE);
        let site = |rights: &Rights| rights.code_site().map(|site| site.to_string());
        let with = |first: &str, second: LoadData| {
            let rights = process_at(first);
            rights.add_page(PipelineId::new(), TEST_WEBVIEW_ID, &second);
            site(&rights)
        };
        assert_eq!(
            site(&process_at("https://www.a.com/x")).as_deref(),
            Some("a.com")
        );
        assert_eq!(
            site(&process_at("http://127.0.0.1:81/")).as_deref(),
            Some("127.0.0.1")
        );
        for other in [
            "http://a.com/",
            "http://localhost/",
            "file:///a.html",
            "data:text/html,a",
            "about:blank",
        ] {
            assert_eq!(site(&process_at(other)), None, "{other}");
        }
        let a = Some("a.com".to_owned());
        assert_eq!(with("https://a.com/", load("https://b.a.com/")), a);
        assert_eq!(with("about:blank", load("https://a.com/")), a);
        assert_eq!(with("https://a.com/", load("about:blank")), a);
        assert_eq!(
            with(
                "https://a.com/",
                load_from("https://a.com/", "about:srcdoc")
            ),
            a
        );
        for other in ["https://b.com/", "http://a.com/", "data:text/html,a"] {
            assert_eq!(with("https://a.com/", load(other)), None, "{other}");
            assert_eq!(with(other, load("https://a.com/")), None, "{other}");
        }
        assert_eq!(
            with("https://a.com/", load_from("http://a.com/", "about:srcdoc")),
            None
        );
        let mut sandboxed = load("https://a.com/");
        sandboxed.creation_sandboxing_flag_set =
            SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG;
        assert_eq!(with("https://a.com/", sandboxed), None);
        let private = process_at("https://a.com/");
        private.store_no_code();
        assert_eq!(site(&private), None);
        // The user went on after a warning about the certificate.
        let doubted = process_at("https://doubted.test/");
        assert!(site(&doubted).is_some());
        doubted_sites::note("www.doubted.test");
        assert_eq!(site(&doubted), None);
    }

    #[test]
    fn machine_code_stays_with_its_site() {
        let [first, second, other] = [
            "https://one.test/",
            "https://b.one.test/",
            "https://two.test/",
        ]
        .map(process_at);
        assert!(first.stored_code().code.is_none());
        first.store_code(&[1, 2], None, 0);
        // Too soon.
        first.store_code(&[3], None, 0);
        assert_eq!(*second.stored_code().code.unwrap(), [1, 2]);
        assert!(second.may_ask_for_code());
        assert!(!second.may_ask_for_code(), "it can ask once");
        assert!(other.stored_code().code.is_none());
        let third = || process_at("https://one.test/");
        // The first process got nothing from here, so that this cannot be why it crashed.
        first.note_crash();
        assert!(third().stored_code().code.is_some());
        second.note_crash();
        assert!(third().stored_code().code.is_none());
        first.known.write().code.stored = None;
        first.store_code(&[1, 2], None, 0);
        assert!(third().stored_code().code.is_none());
    }

    #[test]
    fn code_that_was_given_keeps_its_day() {
        PipelineNamespace::install(TEST_NAMESPACE);
        let process = || process_at("https://line.test/");
        let place = process().code_place().unwrap();
        let day = || code_store::get(&place).map(|(_, day)| day);
        code_store::put(place.clone(), &[1], Day::ago(13), code_files::epoch());
        let given = process();
        assert!(given.stored_code().code.is_some());
        given.store_code(&[1, 2], None, 0);
        assert_eq!(day(), Some(Day::ago(13)));
        // Two days later there is nothing, and what the process stores is not taken either.
        given.known.write().code.line = Some(Day::ago(15));
        given.known.write().code.stored = None;
        given.store_code(&[1, 2, 3], None, 0);
        assert_eq!(*process().stored_code().code.unwrap(), [1, 2]);
        let new = process_at("https://new-line.test/");
        assert!(new.stored_code().code.is_none());
        new.store_code(&[1], None, 0);
        let place = new.code_place().unwrap();
        assert_eq!(code_store::get(&place).unwrap().1, Day::today());
    }

    #[test]
    fn a_frame_elsewhere_leaves_nothing_for_the_tabs_of_its_site() {
        PipelineNamespace::install(TEST_NAMESPACE);
        let process = || process_at("https://framed.test/");
        let in_frame = || {
            let rights = process();
            rights.known.write().code.is_fleeting = true;
            rights
        };
        in_frame().store_code(&[1], None, 0);
        assert!(process().stored_code().code.is_none());
        assert_eq!(*in_frame().stored_code().code.unwrap(), [1]);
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
    fn processes_say_for_their_own_tabs_that_the_mouse_has_left_a_link() {
        let rights = process_at("https://a.com/");
        let mut message = CoreResourceMsg::LeaveLink(TEST_WEBVIEW_ID, CrossProcessInstant::now());
        assert!(!rights.check_resource_message(&mut message));
        rights.note_webview(TEST_WEBVIEW_ID);
        assert!(rights.check_resource_message(&mut message));
    }

    #[test]
    fn processes_give_up_their_own_prepared_pages_only() {
        let rights = process_at("https://a.com/");
        let mut message = CoreResourceMsg::GiveUpPrepared(TEST_WEBVIEW_ID);
        assert!(!rights.check_resource_message(&mut message));
        rights.note_webview(TEST_WEBVIEW_ID);
        assert!(rights.check_resource_message(&mut message));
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
                // Another one, not to remove the page that is asked about.
                PipelineNamespace::install(servo_base::id::PipelineNamespaceId(99));
                while !is_over.load(std::sync::atomic::Ordering::Relaxed) {
                    rights.remove_page(PipelineId::new());
                }
            });
            for _ in 0..10_000 {
                let mut request = page_request("https://a.com/", "https://a.com/b");
                assert!(rights.check_request(&mut request));
            }
            is_over.store(true, std::sync::atomic::Ordering::Relaxed);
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
        assert!(!web.check_load(&load("sanderling://settings/")));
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
            CoreResourceMsg::GetCookieStringForUrl(
                url(address),
                sender,
                CookieSource::HTTP,
                place,
                TEST_WEBVIEW_ID,
            )
        };
        assert!(!rights.check_resource_message(&mut ask("https://b.com/")));
        let mut message = ask("https://a.com/");
        assert!(rights.check_resource_message(&mut message));
        let CoreResourceMsg::GetCookieStringForUrl(_, _, source, place, _) = message else {
            unreachable!()
        };
        // Not those for the network.
        assert!(matches!(source, CookieSource::NonHTTP));
        // It has said that it is in a tab of another site as if it were part of that.
        assert!(place.is_foreign);
    }

    #[test]
    fn processes_know_only_the_tabs_they_are_in() {
        let top = |address: &str| url(address).origin();
        let mut framed = load("https://a.com/");
        framed.parent_place = Some(FramePlace::of_page(&top("https://news.b.com/"), None));
        let rights = process(&framed);
        let checked = |address: &str| {
            let mut place = FramePlace::of_page(&top(address), None);
            rights.check_place(&mut place);
            (place.top == top(address), place.is_foreign)
        };
        assert_eq!(checked("https://a.com/"), (true, false));
        assert_eq!(checked("https://b.com/"), (true, true));
        assert_eq!(checked("https://c.com/"), (false, true));
        assert_eq!(checked("chrome-extension://abcdefghijklmnopabcdefghijklmnop/"), (false, true));
    }

    #[test]
    fn frames_only_capture_what_they_are_allowed() {
        use embedder_traits::capture::{AudioWish, VideoWish};

        let top = url("https://b.com/").origin();
        let framed = |allow| {
            let mut load = load("https://a.com/");
            load.parent_place = Some(FramePlace::of_page(&top, None));
            let own = load.url.origin();
            let features = FrameFeatures::for_frame(allow, &own, &top, None, &Default::default());
            load.frame_features = Some(features);
            let rights = process(&load);
            rights.note_webview(TEST_WEBVIEW_ID);
            rights
        };
        let camera = CaptureWish::Devices { audio: None, video: Some(VideoWish::default()) };
        let both = CaptureWish::Devices {
            audio: Some(AudioWish::default()),
            video: Some(VideoWish::default()),
        };
        let screen = CaptureWish::Screen(VideoWish::default());
        let own = url("https://a.com/").origin();
        let may = |rights: &Rights, wish: &CaptureWish| {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            let message =
                EmbedderMsg::Capture(TEST_WEBVIEW_ID, own.clone(), Box::new(wish.clone()), callback);
            rights.check_embedder_message(&message)
        };
        assert!(!may(&framed(""), &camera));
        assert!(may(&framed("camera"), &camera));
        assert!(!may(&framed("camera"), &both));
        assert!(!may(&framed("camera; microphone"), &screen));
        assert!(may(&framed("camera; microphone; display-capture"), &both));
        // The same site has a tab too, but another one.
        let rights = framed("");
        PipelineNamespace::install(TEST_NAMESPACE);
        rights.add_page(PipelineId::new(), WebViewId::new(PainterId::next()), &load("https://a.com/"));
        assert!(!may(&rights, &camera));
        rights.add_page(PipelineId::new(), TEST_WEBVIEW_ID, &load("https://a.com/"));
        assert!(may(&rights, &camera));
    }

    #[test]
    fn frames_only_fill_the_screen_if_they_are_allowed() {
        let top = url("https://b.com/").origin();
        let framed = |allow, header| {
            let mut load = load("https://a.com/");
            load.parent_place = Some(FramePlace::of_page(&top, None));
            let own = load.url.origin();
            let declared = DeclaredFeatures::parse(header, &top);
            load.frame_features =
                Some(FrameFeatures::for_frame(allow, &own, &top, None, &declared));
            let rights = process(&load);
            rights.note_webview(TEST_WEBVIEW_ID);
            rights
        };
        let may = |rights: &Rights, is_full| {
            let message = EmbedderMsg::NotifyFullscreenStateChanged(TEST_WEBVIEW_ID, is_full);
            rights.check_embedder_message(&message)
        };
        assert!(!may(&framed("", ""), true));
        assert!(may(&framed("", ""), false));
        assert!(may(&framed("fullscreen", ""), true));
        assert!(may(&framed("fullscreen *", ""), true));
        assert!(!may(&framed("fullscreen *", "fullscreen=()"), true));
        assert!(!may(&framed("fullscreen 'none'", ""), true));
        assert!(!may(&framed("fullscreen https://c.com", ""), true));
        // The page of the tab itself.
        let rights = process(&load("https://a.com/"));
        rights.note_webview(TEST_WEBVIEW_ID);
        assert!(may(&rights, true));
    }

    #[test]
    fn pages_cannot_reach_the_storage_service_past_the_gateway() {
        use storage_traits::client_storage::{StorageIdentifier, StorageType};

        let rights = process_at("https://a.com/");
        let obtain = |origin: &str| {
            let (sender, _receiver) = generic_channel::channel().unwrap();
            ClientStorageThreadMessage::ObtainBottleMap {
                storage_type: StorageType::Local,
                webview: None,
                storage_identifier: StorageIdentifier::IndexedDB,
                origin: url(origin).origin(),
                sender,
            }
        };
        // Pages have no need for these. The browser's own managers do that.
        assert!(!rights.check_client_storage(&obtain("https://a.com/")));
        assert!(!rights.check_client_storage(&obtain("https://b.com/")));

        let (sender, _receiver) = generic_channel::channel().unwrap();
        assert!(
            !rights.check_client_storage(&ClientStorageThreadMessage::CreateDatabase {
                bottle_id: 1,
                name: "victim".into(),
                sender,
            })
        );
        let (sender, _receiver) = generic_channel::channel().unwrap();
        assert!(
            !rights.check_client_storage(&ClientStorageThreadMessage::DeleteDatabase {
                bottle_id: 1,
                name: "victim".into(),
                sender,
            })
        );
        let (sender, _receiver) = generic_channel::channel().unwrap();
        assert!(!rights.check_client_storage(&ClientStorageThreadMessage::Exit(sender)));

        // The StorageManager API (navigator.storage.persisted()) is still allowed for the
        // page's own origin and refused for another's: the reply carries a bool, not a handle.
        let persisted = |origin: &str| {
            let (sender, _receiver) = GenericCallback::new_blocking().unwrap();
            ClientStorageThreadMessage::Persisted {
                origin: url(origin).origin(),
                sender,
            }
        };
        assert!(rights.check_client_storage(&persisted("https://a.com/")));
        assert!(!rights.check_client_storage(&persisted("https://b.com/")));
    }

    #[test]
    fn clipboard_activation_is_per_webview() {
        PipelineNamespace::install(TEST_NAMESPACE);
        let typed_in = TEST_WEBVIEW_ID;
        let other = WebViewId::mock_for_testing(BrowsingContextId::new());

        // No input anywhere yet.
        assert!(!was_there_input(typed_in, PASTE_TIME));
        assert!(!was_there_input(other, PASTE_TIME));

        // The user typed in one webview. Only that webview's recent input counts.
        note_input(typed_in);
        assert!(was_there_input(typed_in, PASTE_TIME));
        assert!(!was_there_input(other, PASTE_TIME));

        // Through the embedder check: a web process may read the clipboard only for a tab it owns
        // a page in, and only just after input in that tab.
        let rights = process_at("https://a.com/");
        rights.note_webview(other);
        let clipboard = |webview| {
            let (callback, _receiver) =
                GenericCallback::<Result<String, String>>::new_blocking().unwrap();
            EmbedderMsg::GetClipboardText(webview, callback)
        };
        // Owns `other`, but there was no input there.
        assert!(!rights.check_embedder_message(&clipboard(other)));
        // There was input in `typed_in`, but this process has no page in it.
        assert!(!rights.check_embedder_message(&clipboard(typed_in)));
        // Owns the tab and there was input in it: allowed.
        note_input(other);
        assert!(rights.check_embedder_message(&clipboard(other)));
        // That was no paste, so there are no pictures or files.
        let files = |webview| {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            EmbedderMsg::GetClipboardFiles(webview, callback)
        };
        assert!(!rights.check_embedder_message(&files(other)));
        // After one, the process it was for gets them, once.
        rights.note_paste(other);
        assert!(!process_at("https://b.com/").check_embedder_message(&files(other)));
        assert!(rights.check_embedder_message(&files(other)));
        assert!(!rights.check_embedder_message(&files(other)));
        assert!(rights.take_paste(other, |paste| &mut paste.can_have_files));
        assert!(!rights.take_paste(other, |paste| &mut paste.can_have_files));
        // The same goes for the HTML. Typing alone is not enough, as it is for the text.
        let html = |webview| {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            EmbedderMsg::GetClipboardHtml(webview, callback)
        };
        assert!(rights.check_embedder_message(&html(other)));
        assert!(!rights.check_embedder_message(&html(other)));
        // Not in a tab where it has no page.
        rights.note_paste(typed_in);
        assert!(!rights.check_embedder_message(&files(typed_in)));
        assert!(!rights.check_embedder_message(&html(typed_in)));
        // After the tab closes its input no longer authorizes a read.
        forget_input(other);
        assert!(!rights.check_embedder_message(&clipboard(other)));

        // The page that waits gets an answer all the same.
        struct NoWaker;
        impl EventLoopWaker for NoWaker {
            fn clone_box(&self) -> Box<dyn EventLoopWaker> {
                Box::new(NoWaker)
            }

            fn wake(&self) {}
        }
        let (to_browser, browser) = crossbeam_channel::unbounded();
        let page = embedder(to_browser, Box::new(NoWaker), &rights);
        let (callback, answer) = GenericCallback::new_blocking().unwrap();
        page.send(EmbedderMsg::GetClipboardText(other, callback))
            .unwrap();
        assert!(answer.recv().unwrap().is_err());
        assert!(browser.try_recv().is_err());
    }

    // Neither the page nor its process decides about the permissions of an extension.
    #[test]
    fn extensions_need_permission_for_the_clipboard() {
        set_clipboard_access(|id| ClipboardAccess {
            can_read: matches!(id, "reads" | "both"),
            can_write: matches!(id, "writes" | "both"),
        });
        // Another one than that of the other tests, which would have the same tabs otherwise.
        PipelineNamespace::install(PipelineNamespaceId(TEST_NAMESPACE.0 + 1));
        let get = |webview| {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            EmbedderMsg::GetClipboardText(webview, callback)
        };
        let set = |webview| EmbedderMsg::SetClipboardText(webview, "text".into());
        let ask = |webview, id: &str| {
            let (sender, _receiver) = generic_channel::channel().unwrap();
            EmbedderMsg::GetClipboardAccess(webview, id.into(), sender)
        };

        for (id, can_read, can_write) in [
            ("neither", false, false),
            ("reads", true, false),
            ("writes", false, true),
            ("both", true, true),
        ] {
            let tab = WebViewId::mock_for_testing(BrowsingContextId::new());
            let rights = process_at(&format!("chrome-extension://{id}/page.html"));
            // Not in a tab where it has no page.
            assert!(!rights.check_embedder_message(&get(tab)), "{id}");
            assert!(!rights.check_embedder_message(&set(tab)), "{id}");
            rights.note_webview(tab);
            let may = |message| rights.check_embedder_message(&message);
            assert_eq!(may(get(tab)), can_read, "{id}");
            assert_eq!(may(set(tab)), can_write, "{id}");
            assert_eq!(may(EmbedderMsg::ClearClipboard(tab)), can_write, "{id}");
            // It learns only about itself.
            assert!(may(ask(tab, id)));
            assert!(!may(ask(tab, "other")));
            // As web pages, after a key or a click.
            note_input(tab);
            assert!(may(get(tab)) && may(set(tab)), "{id}");
        }

        // Web pages, also those in files, can never write without either.
        for url in ["https://example.com/", "file:///home/page.html"] {
            let tab = WebViewId::mock_for_testing(BrowsingContextId::new());
            let rights = process_at(url);
            rights.note_webview(tab);
            assert!(!rights.check_embedder_message(&set(tab)), "{url}");
            assert!(!rights.check_embedder_message(&EmbedderMsg::ClearClipboard(tab)), "{url}");
            note_input(tab);
            assert!(rights.check_embedder_message(&set(tab)), "{url}");
        }
    }

    // What is written can take longer than a click counts, but only once for each click.
    #[test]
    fn a_begun_write_to_the_clipboard_can_end_later() {
        PipelineNamespace::install(PipelineNamespaceId(TEST_NAMESPACE.0 + 2));
        let tab = WebViewId::mock_for_testing(BrowsingContextId::new());
        let other = WebViewId::mock_for_testing(BrowsingContextId::new());
        let rights = process_at("https://example.com/");
        rights.note_webview(tab);
        let may = |message| rights.check_embedder_message(&message);
        let begin = |webview| EmbedderMsg::BeginClipboardWrite(webview);
        let write = |webview, contents| {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            EmbedderMsg::SetClipboard(webview, contents, callback)
        };
        let text = || ClipboardContents {
            text: Some("text".into()),
            ..Default::default()
        };

        assert!(!may(begin(tab)) && !may(write(tab, text())));
        note_input(tab);
        note_input(other);
        assert!(!may(write(tab, text())), "nothing has begun");
        assert!(!may(begin(other)));
        assert!(may(begin(tab)));
        forget_input(tab);
        assert!(!may(write(other, text())));
        assert!(may(write(tab, text())));
        assert!(!may(write(tab, text())), "a second time");

        let picture = |width, height, length| ClipboardContents {
            picture: Some(ClipboardPicture {
                width,
                height,
                pixels: GenericSharedMemory::from_byte(0, length),
            }),
            ..Default::default()
        };
        for (contents, is_fine) in [
            (ClipboardContents::default(), false),
            (picture(2, 3, 24), true),
            (picture(2, 3, 23), false),
            (picture(0, 0, 0), false),
            (picture(u32::MAX, u32::MAX, 4), false),
            (picture(1 << 31, 2, 0), false),
        ] {
            note_input(tab);
            assert!(may(begin(tab)));
            assert_eq!(may(write(tab, contents)), is_fine);
        }
    }

    // A paste lets a page take the files only after it has looked at the paste. A process cannot
    // skip the look and reach the file picker, which is what hands over the paths — so files left
    // from an earlier paste (another frame's, another origin's) can never be taken on a new paste.
    #[test]
    fn the_paste_file_picker_needs_a_look_first() {
        let tab = TEST_WEBVIEW_ID;
        let rights = process_at("https://a.com/");
        rights.note_webview(tab);

        let look = || {
            let (callback, _receiver) = GenericCallback::new_blocking().unwrap();
            EmbedderMsg::GetClipboardFiles(tab, callback)
        };
        let picker = || FilePickerRequest {
            origin: url("https://a.com/").origin(),
            current_paths: Vec::new(),
            filter_patterns: Vec::new(),
            allow_select_multiple: true,
            accept_current_paths_for_testing: false,
            select_directory: false,
            is_drop: false,
            is_paste: true,
        };

        // Freshly pasted into, but the process has not looked yet: the paste file picker is refused,
        // so it cannot grab paths left from an earlier paste.
        rights.note_paste(tab);
        assert!(!rights.check_file_picker(tab, &mut picker()));
        // Having looked (GetClipboardFiles), the paste picker is allowed once.
        assert!(rights.check_embedder_message(&look()));
        assert!(rights.check_file_picker(tab, &mut picker()));
        // Only once per paste.
        assert!(!rights.check_file_picker(tab, &mut picker()));

        // A second paste again needs its own look before the picker.
        rights.note_paste(tab);
        assert!(!rights.check_file_picker(tab, &mut picker()));
        assert!(rights.check_embedder_message(&look()));
        assert!(rights.check_file_picker(tab, &mut picker()));
    }

    /// A process with [`TEST_PIPELINE_ID`], and pages with other names that it does not have.
    fn drawing_process() -> (Rights, [PipelineId; 2], WebViewId) {
        let rights = process_at("https://www.a.com/");
        rights.note_webview(TEST_WEBVIEW_ID);
        PipelineNamespace::install(PipelineNamespaceId(TEST_NAMESPACE.0 + 3));
        let others = [PipelineId::new(), PipelineId::new()];
        (rights, others, WebViewId::new(PainterId::next()))
    }

    fn may_say(rights: &Rights, mut message: PaintMessage) -> bool {
        rights.check_paint_message(&mut message, &WebRenderExternalImageIdManager::default())
    }

    #[test]
    fn processes_draw_only_their_own_pages() {
        let (rights, [other, another], other_tab) = drawing_process();
        let (own, tab) = (TEST_PIPELINE_ID, TEST_WEBVIEW_ID);
        let scrolled = Default::default;
        let list = |tab, page: PipelineId, whose_node: PipelineId| {
            let (size, rect) = (Default::default(), Default::default());
            let epoch = Default::default();
            let axes = AxesScrollSensitivity { x: ScrollType::Script, y: ScrollType::Script };
            let mut list = PaintDisplayListInfo::new(size, rect, whose_node.into(), epoch, axes, true);
            list.pipeline_id = page.into();
            PaintMessage::SendDisplayList {
                webview_id: tab,
                display_list_descriptor: Default::default(),
                display_list_info: Box::new(list),
                display_list_data: SerializableDisplayListPayload {
                    items_data: Vec::new(),
                    spatial_tree: Vec::new(),
                },
            }
        };
        let node = |page: PipelineId| ExternalScrollId(7, page.into());
        // Each with the tab, the page, and the page that a part of it belongs to.
        let messages: [&dyn Fn(WebViewId, PipelineId) -> PaintMessage; 8] = [
            &|tab, page| list(tab, page, page),
            &|tab, page| PaintMessage::SendInitialTransaction(tab, page.into()),
            &|tab, page| PaintMessage::PipelineExited(tab, page, PipelineExitSource::Script),
            &|tab, page| PaintMessage::ScrollNodeByDelta(tab, page.into(), scrolled(), node(page)),
            &|tab, page| PaintMessage::UpdateEpoch {
                webview_id: tab,
                pipeline_id: page,
                epoch: Default::default(),
            },
            &|tab, page| {
                PaintMessage::DelayNewFrameForCanvas(tab, page, Default::default(), Vec::new())
            },
            &|tab, page| PaintMessage::GenerateImageKeysForPipeline(tab, page, None),
            &|_, page| PaintMessage::PainterNote(PainterNote::RemoveOpacities(page)),
        ];
        for message in messages {
            let name = format!("{:?}", message(tab, own));
            assert!(may_say(&rights, message(tab, own)), "{name} of its own page");
            assert!(!may_say(&rights, message(tab, other)), "{name} of another page");
            if name != "PainterNote" {
                assert!(!may_say(&rights, message(other_tab, own)), "{name} in another tab");
            }
        }
        assert!(!may_say(&rights, list(tab, own, other)), "it would scroll another page");
        let scroll = PaintMessage::ScrollNodeByDelta(tab, own.into(), scrolled(), node(other));
        assert!(!may_say(&rights, scroll));
        let nobody = WebRenderPipelineId(own.namespace_id.0, 0);
        assert!(!may_say(&rights, PaintMessage::SendInitialTransaction(tab, nobody)));

        // The painter hears of a page after its end, too. The process is no longer in the tab then.
        let zoom = || PaintMessage::Viewport(tab, Default::default());
        assert!(may_say(&rights, zoom()));
        rights.remove_page(own);
        assert!(may_say(&rights, list(tab, own, own)));
        assert!(!may_say(&rights, zoom()));

        // It makes the pages of frames itself, until they go to another process.
        rights.set_namespace(other.namespace_id);
        assert!(may_say(&rights, list(tab, other, other)));
        rights.note_page_elsewhere(other);
        assert!(!may_say(&rights, list(tab, other, other)));
        assert!(may_say(&rights, list(tab, another, another)));
        rights.note_page(other, tab);
        assert!(may_say(&rights, list(tab, other, other)), "it has come back");
    }

    #[test]
    fn processes_use_only_names_that_they_have_made() {
        let (rights, [other_page, _], other_tab) = drawing_process();
        rights.set_namespace(TEST_NAMESPACE);
        let (own, other) = (TEST_NAMESPACE, other_page.namespace_id);
        // A worker of the process has names of another kind.
        let worker = PipelineNamespaceId(other.0 + 1);
        rights.known.write().namespaces.insert(worker);
        let state = |namespace_id| HistoryStateId { namespace_id, index: Index::new(1).unwrap() };
        let store = |namespace_id| CookieStoreId { namespace_id, index: Index::new(1).unwrap() };
        let router = |namespace_id| MessagePortRouterId { namespace_id, index: Index::new(1).unwrap() };
        let channels = |namespace_id| BroadcastChannelRouterId { namespace_id, index: Index::new(1).unwrap() };
        let port = |namespace_id| MessagePortId { namespace_id, index: Index::new(1).unwrap() };
        let here = || url("https://www.a.com/");
        let place = || FramePlace { top: here().origin(), is_foreign: false };

        let may = |mut message| rights.check_resource_message(&mut message);
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let ask = |space| CoreResourceMsg::GetHistoryState(state(space), sender.clone());
        for (space, is_right) in [(own, true), (worker, true), (other, false)] {
            assert_eq!(may(ask(space)), is_right);
            assert_eq!(may(CoreResourceMsg::SetHistoryState(state(space), Vec::new())), is_right);
            assert_eq!(may(CoreResourceMsg::RemoveHistoryStates(vec![state(space)])), is_right);
            assert_eq!(may(CoreResourceMsg::RemoveCookieListener(store(space))), is_right);
            let cookies =
                CoreResourceMsg::GetAllCookieDataForUrlAsync(store(space), here(), None, place());
            assert_eq!(may(cookies), is_right);
            let may = |message| rights.check_script_message(&message);
            use ScriptToConstellationMessage as Message;
            assert_eq!(may(Message::RemoveMessagePortRouter(router(space))), is_right);
            assert_eq!(may(Message::NewMessagePort(router(own), port(space))), is_right);
            assert_eq!(may(Message::NewMessagePort(router(space), port(own))), is_right);
            let complete = Message::CompleteMessagePortTransfer(router(space), vec![port(other)]);
            assert_eq!(may(complete), is_right);
            let leave = Message::RemoveBroadcastChannelRouter(channels(space), here().origin());
            assert_eq!(may(leave), is_right);
        }

        // Of several, only its own are deleted.
        let mut message = CoreResourceMsg::RemoveHistoryStates(vec![state(other), state(own)]);
        assert!(rights.check_resource_message(&mut message));
        assert!(matches!(&message, CoreResourceMsg::RemoveHistoryStates(left) if left[..] == [state(own)]));

        // The tab has come back to what a page of another process has left.
        rights.note_history_states(&Some(state(other)));
        assert!(may(ask(other)));

        // What the browser counts for a page.
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let count =
            |page| CoreResourceMsg::TotalSizeOfInFlightKeepAliveRecords(page, sender.clone());
        assert!(may(count(TEST_PIPELINE_ID)) && !may(count(other_page)));

        // Each tab has a session of its own, and all share the rest.
        let may = |message| rights.check_local_storage(&message);
        let (sender, _receiver) = generic_channel::channel().unwrap();
        for (kind, tab, is_right) in [
            (WebStorageType::Session, TEST_WEBVIEW_ID, true),
            (WebStorageType::Session, other_tab, false),
            (WebStorageType::Local, other_tab, true),
        ] {
            let origin = here().origin();
            let length = WebStorageThreadMsg::Length(sender.clone(), kind, tab, origin);
            assert_eq!(may(length), is_right, "{kind:?}");
        }
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let copy = |src, dest| WebStorageThreadMsg::Clone { sender: sender.clone(), src, dest };
        assert!(may(copy(TEST_WEBVIEW_ID, TEST_WEBVIEW_ID)));
        assert!(!may(copy(other_tab, TEST_WEBVIEW_ID)) && !may(copy(TEST_WEBVIEW_ID, other_tab)));
    }

    #[test]
    fn extensions_hear_only_from_the_page_that_speaks() {
        let (rights, [other_page, _], other_tab) = drawing_process();
        let may = |message| rights.check_embedder_message(&message);
        let (tab, page) = (TEST_WEBVIEW_ID, TEST_PIPELINE_ID);
        for (tab, page, is_right) in [
            (tab, page, true),
            (tab, other_page, false),
            (other_tab, page, false),
        ] {
            let message = WorldMessage {
                world: String::new(),
                document: WorldDocumentId(page),
                url: url("https://www.a.com/").into_url(),
                site: url("https://www.a.com/").into_url(),
                is_top_level: true,
                body: String::new(),
            };
            let answer = GenericCallback::new(|_| {}).unwrap();
            assert_eq!(may(EmbedderMsg::WorldMessage(tab, message, answer)), is_right);
            let closed = EmbedderMsg::WorldDocumentClosed(tab, WorldDocumentId(page));
            assert_eq!(may(closed), is_right);
        }
    }

    #[test]
    fn processes_say_nothing_that_would_end_the_browser() {
        let (rights, [other_page, _], other_tab) = drawing_process();
        let may = |message| rights.check_embedder_message(&message);
        let control = |webview_id, pipeline_id| EmbedderControlId {
            webview_id,
            pipeline_id,
            index: Default::default(),
        };
        let (tab, page) = (TEST_WEBVIEW_ID, TEST_PIPELINE_ID);
        let rect = || PipelineRect { pipeline_id: page, rect: Default::default() };
        for (control, is_right) in [
            (control(tab, page), true),
            (control(tab, other_page), false),
            (control(other_tab, page), false),
        ] {
            assert_eq!(may(EmbedderMsg::HideEmbedderControl(control)), is_right);
            let tip = TooltipRequest { text: String::new() };
            let tip = EmbedderControlRequest::Tooltip(tip);
            let show = EmbedderMsg::ShowEmbedderControl(control, rect(), tip);
            assert_eq!(may(show), is_right);
        }
        let files = EmbedderControlRequest::FilePicker(FilePickerRequest {
            origin: url("https://www.a.com/").origin(),
            current_paths: Vec::new(),
            filter_patterns: Vec::new(),
            allow_select_multiple: true,
            accept_current_paths_for_testing: false,
            select_directory: false,
            is_drop: false,
            is_paste: false,
        });
        let show = EmbedderMsg::ShowEmbedderControl(control(tab, page), rect(), files);
        assert!(!may(show));

        let (sender, _receiver) = generic_channel::channel().unwrap();
        for font in [
            FontIdentifier::Web(url("https://www.a.com/font")),
            FontIdentifier::ArrayBuffer(Default::default()),
        ] {
            let painter = PainterId::from(tab);
            let (size, flags) = (Default::default(), Default::default());
            let options = Default::default();
            let mut message = SystemFontServiceMessage::GetFontInstance(
                painter, font, size, flags, options, Vec::new(), sender.clone(),
            );
            assert!(!rights.check_font_message(&mut message));
        }

        // A request that outlives its page is counted for that one.
        for (page, is_sent) in [(None, true), (Some(page), true), (Some(other_page), false)] {
            let mut request = request("https://www.a.com/", "https://www.a.com/").pipeline_id(page);
            request.keep_alive = true;
            assert_eq!(rights.check_request(&mut request), is_sent);
            assert_eq!(request.keep_alive, page.is_some());
        }
        let collect = ScriptToConstellationMessage::TriggerGarbageCollection;
        assert!(!rights.check_script_message(&collect));
    }

    #[test]
    fn frames_get_new_pages_with_names_of_their_process() {
        let (rights, [page, _], _) = drawing_process();
        assert!(!rights.has_made(page) && !rights.has_made(TEST_PIPELINE_ID));
        rights.set_namespace(page.namespace_id);
        assert!(rights.has_made(page) && !rights.has_made(TEST_PIPELINE_ID));
    }

    #[test]
    fn processes_change_only_their_own_pictures_and_fonts() {
        let (rights, _, other_tab) = drawing_process();
        let images = WebRenderExternalImageIdManager::default();
        let space = IdNamespace(5);
        let [mine, other, given] = [3, 4, 9].map(|number| ImageKey::new(space, number));
        let painter = PainterId::from(TEST_WEBVIEW_ID);

        // The painter gets to know whose the name will be.
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let mut message = PaintMessage::GenerateImageKey(TEST_WEBVIEW_ID, sender, None);
        assert!(rights.check_paint_message(&mut message, &images));
        let PaintMessage::GenerateImageKey(.., Some(keys)) = message else {
            panic!("nobody notes the name");
        };
        keys.add(mine.0, mine.1);

        let left = |updates: Vec<ImageUpdate>| {
            let mut message = PaintMessage::UpdateImages(painter, updates.into());
            let is_sent = rights.check_paint_message(&mut message, &images);
            let PaintMessage::UpdateImages(_, updates) = message else {
                unreachable!();
            };
            is_sent.then_some(updates.len())
        };
        let delete = ImageUpdate::DeleteImage;
        assert_eq!(left(vec![delete(mine)]), Some(1));
        assert_eq!(left(vec![delete(mine), delete(other)]), Some(1));
        assert_eq!(left(vec![delete(other), ImageUpdate::DeleteSnapshot(other)]), None);

        // A canvas that another process has handed over.
        let proof = images.expect_webgl_key(given, Drawer::WebGl);
        for (proof, is_given) in [(proof ^ 1, None), (proof, Some(1))] {
            _ = rights.check_paint_message(&mut PaintMessage::TakeOverImage(given, proof), &images);
            assert_eq!(left(vec![delete(given)]), is_given);
        }

        let font = |number| FontKey::new(space, number);
        let mut message =
            PaintMessage::RemoveFonts(painter, vec![font(mine.1), font(other.1)], Vec::new());
        assert!(rights.check_paint_message(&mut message, &images));
        let PaintMessage::RemoveFonts(_, fonts, _) = message else {
            unreachable!();
        };
        assert_eq!(fonts, [font(mine.1)]);

        // Of several tabs only its own are drawn.
        let mut message = PaintMessage::GenerateFrame(vec![other_tab, TEST_WEBVIEW_ID]);
        assert!(rights.check_paint_message(&mut message, &images));
        let PaintMessage::GenerateFrame(tabs) = message else {
            unreachable!();
        };
        assert_eq!(tabs, [TEST_WEBVIEW_ID]);
        assert!(!may_say(&rights, PaintMessage::GenerateFrame(vec![other_tab])));
    }

    #[cfg(feature = "multiprocess")]
    #[test]
    fn names_of_fonts_are_noted_before_the_process_gets_them() {
        // Other tests may have chosen channels within a process before, and that stays.
        if std::env::var_os("SANDERLING_TEST_ALONE").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "gateway::tests::names_of_fonts_are_noted_before_the_process_gets_them"])
                .env("SANDERLING_TEST_ALONE", "1")
                .status();
            return assert!(status.unwrap().success());
        }
        servo_config::opts::initialize_options(servo_config::opts::Opts {
            multiprocess: true,
            ..Default::default()
        });
        let (rights, ..) = drawing_process();
        let (sender, receiver) = generic_channel::channel().unwrap();
        let painter = PainterId::from(TEST_WEBVIEW_ID);
        let mut message = SystemFontServiceMessage::GetFontKeysBatch(painter, 2, 1, sender);
        assert!(rights.check_font_message(&mut message));
        let SystemFontServiceMessage::GetFontKeysBatch(.., answer) = message else {
            unreachable!();
        };
        let space = IdNamespace(5);
        let fonts = vec![FontKey::new(space, 1), FontKey::new(space, 2)];
        answer.send((fonts.clone(), vec![FontInstanceKey::new(space, 7)])).unwrap();
        assert_eq!(receiver.recv().unwrap().0, fonts);
        let has = [1, 2, 3, 6, 7, 8].map(|number| rights.keys.has(space, number));
        assert_eq!(has, [true, true, false, false, true, false]);
    }
}
