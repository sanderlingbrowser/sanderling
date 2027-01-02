/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what service workers and the Cache API share.
//!
//! Requests and answers pass between the processes of pages and the browser here as plain data. The
//! browser keeps the bodies that a page may not read ([`hold`]): the page only gets an id for
//! such an answer, which it can put into a cache or give to a page that asked for it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use crossbeam_channel::Sender;
use embedder_traits::{NotificationEvent, NotificationId, PushAnswer};
use http::{HeaderMap, HeaderName, HeaderValue};
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;
use servo_base::id::{PipelineId, ServiceWorkerId, ServiceWorkerRegistrationId, WebViewId};
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use uuid::Uuid;

use crate::ReferrerPolicy;
use crate::cookie_context::{FramePlace, PassedOn};
use crate::pub_domains::reg_suffix;
use crate::request::{CacheMode, CredentialsMode, Destination, RedirectMode, RequestMode};
use crate::response::{Response, ResponseBody, ResponseType};
use crate::sites::Sites;

/// Whose service workers and caches these are. A site that is in a frame of another site has
/// others there than in a tab of its own, as with the files in the network cache.
///
/// <https://storage.spec.whatwg.org/#storage-key>
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct StorageKey {
    pub origin: ImmutableOrigin,
    /// The site of the tab, such as `https://example.com`, if the page is part of another one.
    pub tab_site: Option<String>,
}

impl StorageKey {
    /// `None` if there is nothing that could be found again: for origins that are opaque, and for
    /// places that the gateway did not believe.
    pub fn new(origin: &ImmutableOrigin, place: &FramePlace) -> Option<Self> {
        let ImmutableOrigin::Tuple(scheme, ..) = origin else {
            return None;
        };
        if !matches!(&**scheme, "http" | "https") {
            return None;
        }
        let tab_site = if place.is_foreign {
            let ImmutableOrigin::Tuple(scheme, host, _) = &place.top else {
                return None;
            };
            Some(format!("{scheme}://{}", reg_suffix(&host.to_string())))
        } else {
            None
        };
        Some(Self {
            origin: origin.clone(),
            tab_site,
        })
    }

    /// A name for files and tables. It is different for each key.
    pub fn name(&self) -> String {
        let origin = self.origin.ascii_serialization();
        match &self.tab_site {
            Some(site) => format!("{origin} in {site}"),
            None => origin.into_owned(),
        }
    }
}

/// How many [`WireBytes::Large`] may be in one message. Each is a file descriptor on Linux and macOS, and
/// `ipc-channel` panics if a message has more than 64. The rest has to be [`WireBytes::Small`],
/// whatever its size.
pub const MOST_LARGE_IN_MESSAGE: usize = 32;

/// Bytes on their way to another process.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WireBytes {
    Small(#[serde(with = "serde_bytes")] Vec<u8>),
    Large(GenericSharedMemory),
}

impl WireBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        if bytes.len() > 64 << 10 {
            Self::Large(GenericSharedMemory::from_bytes(&bytes))
        } else {
            Self::Small(bytes)
        }
    }

    /// Without a copy.
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Small(bytes) => bytes,
            Self::Large(memory) => memory,
        }
    }

    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Small(bytes) => bytes,
            Self::Large(memory) => memory.to_vec(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Small(bytes) => bytes.len(),
            Self::Large(memory) => memory.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Names and values, in their order.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct WireHeaders(pub Vec<(String, Vec<u8>)>);

impl WireHeaders {
    pub fn new(headers: &HeaderMap) -> Self {
        let pairs = headers.iter();
        Self(pairs.map(|(name, value)| (name.to_string(), value.as_bytes().to_vec())).collect())
    }

    /// Leaves out what is not allowed in headers.
    pub fn to_map(&self) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in &self.0 {
            if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) &&
                let Ok(value) = HeaderValue::from_bytes(value)
            {
                map.append(name, value);
            }
        }
        map
    }

    /// The first value with this name.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        let mut pairs = self.0.iter();
        let pair = pairs.find(|(other, _)| other.eq_ignore_ascii_case(name));
        pair.map(|(_, value)| &**value)
    }
}

/// A request, for the `fetch` event and for caches.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WireRequest {
    pub method: String,
    pub url: ServoUrl,
    pub headers: WireHeaders,
    pub mode: RequestMode,
    pub credentials: CredentialsMode,
    pub cache: CacheMode,
    pub redirect: RedirectMode,
    /// `None` for no referrer.
    pub referrer: Option<ServoUrl>,
    pub referrer_policy: ReferrerPolicy,
    pub integrity: String,
    pub keep_alive: bool,
    pub destination: Destination,
    pub body: Option<WireBytes>,
}

/// The kind of an answer, as `Response.type` has it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum WireKind {
    Basic,
    Cors,
    Default,
    Error,
    Opaque,
    OpaqueRedirect,
}

impl WireKind {
    /// Whether the page may not read the answer, so that the browser keeps it.
    pub fn is_opaque(self) -> bool {
        matches!(self, Self::Opaque | Self::OpaqueRedirect)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WireBody {
    None,
    Bytes(WireBytes),
}

/// An answer. Of one that a page may not read (`Opaque` and `OpaqueRedirect`), a page process only
/// ever has the kind and `held`. Everything else is empty then, as `Response` shows it to scripts.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WireResponse {
    pub kind: WireKind,
    pub url_list: Vec<ServoUrl>,
    pub status: u16,
    pub status_text: Vec<u8>,
    pub headers: WireHeaders,
    pub body: WireBody,
    pub held: Option<HeldId>,
}

/// An answer that the browser keeps for a page or worker. Only who has made it knows it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct HeldId(pub Uuid);

struct Held {
    /// The page or service worker that asked for it. It goes with it.
    owner: PipelineId,
    /// Later ones have larger numbers.
    number: u64,
    response: Response,
}

/// How many answers a page or worker can have here, and how large they can be together. The oldest
/// ones go first. Whoever keeps one longer finds it gone.
const MOST_HELD: usize = 1_000;
const MOST_HELD_BYTES: usize = 256 << 20;

/// Only used in the process of the browser.
static HELD: LazyLock<Mutex<HashMap<HeldId, Held>>> = LazyLock::new(Default::default);

/// Wakes who waits for more of the body of an answer.
static HELD_GREW: Notify = Notify::const_new();

/// Keeps an answer whose body the page may not read. `response` is what the page would get, with
/// the real one inside, whose body may still be on its way.
pub fn hold(owner: PipelineId, response: Response) -> Option<HeldId> {
    if !matches!(
        response.response_type,
        ResponseType::Opaque | ResponseType::OpaqueRedirect
    ) {
        return None;
    }
    let mut all = HELD.lock();
    let mut own: Vec<_> = all
        .iter()
        .filter(|(_, held)| held.owner == owner)
        .map(|(id, held)| (held.number, *id, size_of_body(&held.response)))
        .collect();
    own.sort_unstable_by_key(|(number, ..)| *number);
    let mut bytes: usize = own.iter().map(|(.., size)| size).sum();
    let mut count = own.len();
    for (_, id, size) in own {
        if count < MOST_HELD && bytes <= MOST_HELD_BYTES {
            break;
        }
        all.remove(&id);
        count -= 1;
        bytes -= size;
    }
    let id = HeldId(Uuid::new_v4());
    let number = next_number();
    all.insert(id, Held { owner, number, response });
    Some(id)
}

fn size_of_body(response: &Response) -> usize {
    match &*response.actual_response().body.lock() {
        ResponseBody::Empty => 0,
        ResponseBody::Receiving(bytes) | ResponseBody::Done(bytes) => bytes.len(),
    }
}

/// The answer, which stays here. Its body is shared, not copied.
pub fn held(id: HeldId) -> Option<Response> {
    HELD.lock().get(&id).map(|held| held.response.clone())
}

/// Call this when more of a body has come, or the end.
pub fn note_held_growth() {
    HELD_GREW.notify_waiters();
}

/// Hands over the body of a held answer while it comes in. False if the rest is missing.
pub async fn read_held(response: &Response, mut then: impl FnMut(Vec<u8>)) -> bool {
    let mut read = 0;
    loop {
        let grew = HELD_GREW.notified();
        tokio::pin!(grew);
        // From here on nothing is missed.
        grew.as_mut().enable();
        let (part, is_done) = match &*response.actual_response().body.lock() {
            ResponseBody::Empty => (vec![], true),
            ResponseBody::Receiving(bytes) => (bytes.get(read..).unwrap_or_default().to_vec(), false),
            ResponseBody::Done(bytes) => (bytes.get(read..).unwrap_or_default().to_vec(), true),
        };
        read += part.len();
        if !part.is_empty() {
            then(part);
        }
        if is_done {
            return true;
        }
        let most = std::time::Duration::from_secs(60);
        if response.aborted.load(Ordering::Acquire) ||
            tokio::time::timeout(most, grew).await.is_err()
        {
            return false;
        }
    }
}

pub fn let_go(id: HeldId) {
    HELD.lock().remove(&id);
}

/// Call this when a page or service worker has ended.
pub fn let_go_all_of(owner: PipelineId) {
    HELD.lock().retain(|_, held| held.owner != owner);
}

/// The script of a worker, or one that it imports, as the browser keeps it on disk.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct StoredScript {
    /// Where it was asked for.
    pub url: ServoUrl,
    /// Where it came from, after redirects, which only imported scripts may have.
    pub final_url: ServoUrl,
    pub headers: WireHeaders,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
    /// Whether the worker may read it, or is from another origin that has not agreed.
    pub is_opaque: bool,
    /// Whether its host was not in the local network when it came.
    pub is_from_internet: bool,
}

/// What the browser wants to know from the network code about a worker's script.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScriptQuestion {
    pub url: ServoUrl,
    /// Whether it is the script itself, not one that it imports.
    pub is_main: bool,
    pub is_module: bool,
    pub origin: ImmutableOrigin,
    pub place: FramePlace,
    pub referrer: Option<ServoUrl>,
    /// Whether the answer may be one from the HTTP cache.
    pub may_be_cached: bool,
}

/// Why a script could not be loaded. The kind decides about the exception that `register` throws.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ScriptFailure {
    Network,
    /// The type is wrong.
    Security,
    /// Leads to another address, which the script of a worker may not.
    Redirect,
    /// The server says that there is no such script, with 404 or 410.
    Gone,
}

/// The scripts of one worker, by the address that they are asked for with.
#[derive(Default)]
pub struct Scripts {
    /// Whether the worker is being installed. Only then it can import what is not here yet.
    pub is_installing: bool,
    pub by_url: HashMap<ServoUrl, Arc<StoredScript>>,
    /// Reads them from the disk, if they are not here.
    pub on_disk: Option<Arc<dyn Fn() -> Vec<StoredScript> + Send + Sync>>,
}

/// How many scripts a worker can import, and how large they can be together.
pub const MOST_SCRIPTS: usize = 2_000;
pub const MOST_SCRIPT_BYTES: usize = 256 << 20;

impl Scripts {
    /// This can wait for the disk.
    pub fn load(&mut self) {
        if self.by_url.is_empty() &&
            let Some(read) = &self.on_disk
        {
            let scripts = read().into_iter();
            self.by_url = scripts.map(|script| (script.url.clone(), Arc::new(script))).collect();
        }
    }

    /// Call this when nobody needs them for now.
    pub fn unload(&mut self) {
        if self.on_disk.is_some() {
            self.by_url.clear();
        }
    }

    /// Returns false if there is no room for it.
    pub fn add(&mut self, script: Arc<StoredScript>) -> bool {
        let bytes: usize = self.by_url.values().map(|script| script.body.len()).sum();
        if self.by_url.len() >= MOST_SCRIPTS || bytes + script.body.len() > MOST_SCRIPT_BYTES {
            return false;
        }
        self.by_url.insert(script.url.clone(), script);
        true
    }
}

/// A worker that runs, as the network code has to know it.
#[derive(Clone)]
pub struct Running {
    pub origin: ImmutableOrigin,
    pub place: FramePlace,
    pub scripts: Arc<Mutex<Scripts>>,
    /// Whether imported scripts may come from the HTTP cache.
    pub may_be_cached: bool,
    /// See [`StoredScript::is_from_internet`].
    pub is_from_internet: bool,
}

/// A registration that has an active worker.
#[derive(Clone, Debug)]
pub struct Active {
    pub registration: ServiceWorkerRegistrationId,
    pub worker: ServiceWorkerId,
    pub scope: ServoUrl,
    /// Whether it listens for requests. If not, these go to the network as if it weren't there.
    pub handles_fetch: bool,
    /// See [`StoredScript::is_from_internet`].
    pub is_from_internet: bool,
    /// The value of `Service-Worker-Navigation-Preload`, if the worker wants pages to be asked for
    /// at the same time.
    pub preload: Option<Vec<u8>>,
}

/// Whose registrations these are, and whether they belong to a private window.
pub type Partition = (StorageKey, bool);

/// What the network code looks up for each request, without asking the constellation. Only used in
/// the process of the browser. Only the constellation changes it, except that the network code
/// notes who controls a page that is about to load.
#[derive(Default)]
struct Tables {
    active: HashMap<Partition, Vec<Active>>,
    controllers: HashMap<PipelineId, (Partition, Active)>,
    running: HashMap<PipelineId, Running>,
    /// Pages that never have a worker, as they are sandboxed.
    barred: HashSet<PipelineId>,
}

static TABLES: LazyLock<RwLock<Tables>> = LazyLock::new(Default::default);

/// Whether there are any workers at all, so that nobody else has to pay for them.
pub fn are_there_any() -> bool {
    let tables = TABLES.read();
    !tables.active.is_empty() || !tables.controllers.is_empty() || !tables.running.is_empty()
}

pub fn set_active(partition: &Partition, active: Vec<Active>) {
    let mut tables = TABLES.write();
    if active.is_empty() {
        tables.active.remove(partition);
    } else {
        tables.active.insert(partition.clone(), active);
    }
}

/// The origins that have workers outside of private windows.
pub fn origins() -> Vec<String> {
    let tables = TABLES.read();
    let normal = tables.active.keys().filter(|(_, is_private)| !is_private);
    normal.map(|(key, _)| key.origin.ascii_serialization().into_owned()).collect()
}

/// <https://w3c.github.io/ServiceWorker/#scope-match-algorithm>
pub fn scope_matches(scope: &ServoUrl, url: &ServoUrl) -> bool {
    let end = url.as_str().find('#').unwrap_or(url.as_str().len());
    url.as_str()[..end].starts_with(scope.as_str())
}

/// The registration that a page at this address would have.
pub fn find_active(partition: &Partition, url: &ServoUrl) -> Option<Active> {
    let tables = TABLES.read();
    let all = tables.active.get(partition)?.iter();
    all.filter(|active| scope_matches(&active.scope, url))
        .max_by_key(|active| active.scope.as_str().len())
        .cloned()
}

pub fn set_controller(page: PipelineId, controller: Option<(Partition, Active)>) {
    let mut tables = TABLES.write();
    match controller {
        Some(controller) => tables.controllers.insert(page, controller),
        None => tables.controllers.remove(&page),
    };
}

/// The worker that controls a page.
pub fn controller(page: PipelineId) -> Option<(Partition, Active)> {
    TABLES.read().controllers.get(&page).cloned()
}

/// This page has no origin, so no worker is to control it. Call this before it loads, or when the
/// server says so.
pub fn bar(page: PipelineId) {
    let mut tables = TABLES.write();
    tables.barred.insert(page);
    tables.controllers.remove(&page);
}

pub fn is_barred(page: PipelineId) -> bool {
    TABLES.read().barred.contains(&page)
}

/// All pages that this worker controls.
pub fn controlled_by(worker: ServiceWorkerId) -> Vec<PipelineId> {
    let tables = TABLES.read();
    let all = tables.controllers.iter();
    all.filter(|(_, (_, active))| active.worker == worker).map(|(page, _)| *page).collect()
}

/// Call this before the worker is started.
pub fn set_running(worker: PipelineId, running: Running) {
    TABLES.write().running.insert(worker, running);
}

pub fn running(worker: PipelineId) -> Option<Running> {
    TABLES.read().running.get(&worker).cloned()
}

/// Call this when a page is gone or a worker has ended.
pub fn forget(client: PipelineId) {
    let mut tables = TABLES.write();
    tables.controllers.remove(&client);
    tables.running.remove(&client);
    tables.barred.remove(&client);
}

/// The network code asks what a worker answers to a request.
pub struct FetchQuestion {
    /// See [`next_number`].
    pub number: u64,
    pub partition: Partition,
    pub registration: ServiceWorkerRegistrationId,
    pub worker: ServiceWorkerId,
    /// The page that asks. For a page that is about to load, its future id.
    pub client: PipelineId,
    pub is_navigation: bool,
    pub is_reload: bool,
    /// The page's thread waits for the answer. It could not start a worker meanwhile.
    pub is_synchronous: bool,
    /// Whether [`ToWorkers::Preload`] follows.
    pub has_preload: bool,
    /// For pages, if the worker asks the server itself.
    pub passed_on: Option<Box<PassedOn>>,
    pub request: WireRequest,
    /// Dropped without an answer if there is no worker any longer that could give one: the request
    /// goes to the network then.
    pub answer: oneshot::Sender<HandledFetch>,
}

/// The parts of a body. `Ok(None)` is the end. If the channel closes without it, the rest is missing.
pub type BodyParts = mpsc::UnboundedReceiver<Result<Option<Vec<u8>>, ()>>;

/// What came of [`FetchQuestion`].
pub enum HandledFetch {
    NotHandled,
    Failed,
    Response(WireResponse, Option<BodyParts>),
}

/// What the browser's threads tell the constellation, which has the workers.
pub enum ToWorkers {
    Fetch(Box<FetchQuestion>),
    /// The answer to the request that went out at the same time as the question with this number.
    Preload(u64, Option<Box<WireResponse>>),
    /// Nobody wants the answer to this question any longer.
    Aborted(u64),
    /// A page is about to load that a registration is for. A good time to look for an update.
    Navigated(Partition, ServiceWorkerRegistrationId),
    /// The script that was asked for with this number.
    Script(u64, Result<StoredScript, ScriptFailure>),
    /// The registrations have been read from the disk. Whoever reads them has them.
    Loaded,
    /// The user or a site wants these sites forgotten, in private windows or in the others. Closes
    /// the channel when nothing is left.
    Forget(Sites, bool, crossbeam_channel::Sender<()>),
    /// Something has happened to a notification of a worker.
    Notification(NotificationId, NotificationEvent),
    /// The tab that was opened for the worker that asked with this number.
    WindowOpened(u64, Option<WebViewId>),
    /// What the browser says to a question about push messages with this number.
    PushAnswer(u64, PushAnswer),
    Push(PushMessage),
}

/// A message of a site's server for the worker of this scope.
pub struct PushMessage {
    pub scope: ServoUrl,
    pub data: Option<Vec<u8>>,
    /// Is called when the worker is done with it, also if it has failed. False if there is no such
    /// worker any longer.
    pub done: Box<dyn FnOnce(bool) + Send>,
}

impl std::fmt::Debug for ToWorkers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ToWorkers")
    }
}

/// The constellation.
static ASKED: Mutex<Option<Sender<ToWorkers>>> = Mutex::new(None);

/// Has everything of this kind sent there.
pub fn answer_with(asked: Sender<ToWorkers>) {
    *ASKED.lock() = Some(asked);
}

/// Returns false if nobody listens.
pub fn tell(message: ToWorkers) -> bool {
    (ASKED.lock().as_ref()).is_some_and(|asked| asked.send(message).is_ok())
}

/// A number that nothing else has during this run of the browser.
pub fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Whether the registrations are being read from the disk.
static IS_LOADING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

/// Whether the registrations are not here yet.
pub fn is_loading() -> bool {
    *IS_LOADING.borrow()
}

/// Until the second call with `false`, no page loads, as nobody knows whether it has a worker.
pub fn set_loading(is_loading: bool) {
    IS_LOADING.send_replace(is_loading);
}

/// Waits for the registrations, for at most two seconds.
pub async fn wait_until_loaded() {
    if *IS_LOADING.borrow() {
        let mut news = IS_LOADING.subscribe();
        let most = std::time::Duration::from_secs(2);
        let _ = tokio::time::timeout(most, news.wait_for(|is_loading| !is_loading)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(url: &str) -> ImmutableOrigin {
        ServoUrl::parse(url).unwrap().origin()
    }

    #[test]
    fn frames_of_other_sites_have_keys_of_their_own() {
        let a = origin("https://www.a.test");
        let b = origin("https://www.b.test");
        let own = FramePlace::of_page(&a, None);
        let in_own = FramePlace::of_page(&a, Some(&own));
        let foreign = FramePlace::of_page(&a, Some(&FramePlace::of_page(&b, None)));
        let key = |place| StorageKey::new(&a, place).unwrap();
        assert_eq!(key(&own), key(&in_own));
        assert_ne!(key(&own), key(&foreign));
        assert_ne!(key(&own).name(), key(&foreign).name());
        let nowhere = FramePlace {
            top: ImmutableOrigin::new_opaque(),
            is_foreign: true,
        };
        assert_eq!(StorageKey::new(&a, &nowhere), None);
        assert_eq!(StorageKey::new(&ImmutableOrigin::new_opaque(), &own), None);
        assert_eq!(StorageKey::new(&origin("chrome-extension://abc"), &own), None);
    }

    #[test]
    fn the_longest_scope_counts() {
        let url = |url| ServoUrl::parse(url).unwrap();
        assert!(scope_matches(&url("https://a.test/x"), &url("https://a.test/xy?z")));
        assert!(scope_matches(&url("https://a.test/x"), &url("https://a.test/x#z")));
        assert!(!scope_matches(&url("https://a.test/x/"), &url("https://a.test/x")));
        assert!(!scope_matches(&url("https://a.test/#x"), &url("https://a.test/#x")));
        let origin = origin("https://a.test");
        let key = StorageKey::new(&origin, &FramePlace::of_page(&origin, None)).unwrap();
        let partition = (key, false);
        let active = |scope| Active {
            registration: ServiceWorkerRegistrationId::new(),
            worker: ServiceWorkerId::new(),
            scope: url(scope),
            handles_fetch: true,
            is_from_internet: true,
            preload: None,
        };
        servo_base::id::PipelineNamespace::install(servo_base::id::PipelineNamespaceId(1));
        let all = ["https://a.test/", "https://a.test/b/", "https://a.test/b/c/"];
        set_active(&partition, all.map(active).to_vec());
        let found = |address| find_active(&partition, &url(address)).map(|found| found.scope);
        assert_eq!(found("https://a.test/b/x"), Some(url("https://a.test/b/")));
        assert_eq!(found("https://a.test/x"), Some(url("https://a.test/")));
        assert_eq!(found("https://b.test/x"), None);
        let private = (partition.0.clone(), true);
        assert!(find_active(&private, &url("https://a.test/x")).is_none());
        set_active(&partition, vec![]);
        assert_eq!(found("https://a.test/x"), None);
    }
}
