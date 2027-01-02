/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the service workers, as the browser has them.
//!
//! Everything is decided here, in the process of the browser: which registrations there are, which
//! state their workers have, which pages they control and when a worker runs. The scripts are
//! loaded here too. A worker runs in a process that already has a page of the same origin in the same
//! place, and hears and says no more than that page could.
//!
//! A worker that does not start or does not answer is left out. The request goes to the network
//! then, so that no site can lock itself away with a broken worker.
//!
//! <https://w3c.github.io/ServiceWorker/>

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use content_security_policy::{CspList, PolicyDisposition, PolicySource};
use embedder_traits::{
    EmbedderMsg, MOST_NOTIFICATION_ACTIONS, NotificationEvent, NotificationId, PushAct, PushAnswer,
};
use http::HeaderMap;
use log::warn;
use net_traits::ReferrerPolicy;
use net_traits::cookie_context::FramePlace;
use net_traits::page_policies;
use net_traits::policy_container::{EmbedderPolicy, PolicyContainer};
use hyper_serde::Serde;
use net_traits::service_workers::{
    self as tables, Active, FetchQuestion, HandledFetch, Partition, PushMessage, Running, ScriptFailure,
    ScriptQuestion, Scripts, StorageKey, StoredScript, ToWorkers, WireResponse, next_number,
    scope_matches,
};
use net_traits::sites::{Sites, site_of};
use parking_lot::Mutex;
use pixels::SharedRasterImage;
use script_traits::ScriptThreadMessage;
use servo_base::generic_channel::{self, GenericCallback, GenericSender};
use servo_base::id::{
    BrowsingContextId, PipelineId, ScriptEventLoopId, ServiceWorkerId,
    ServiceWorkerRegistrationId, TEST_WEBVIEW_ID,
};
use servo_constellation_traits::service_workers::{
    FetchAnswer, FetchEventInfo, FromServiceWorker, NewServiceWorker, NotificationAct,
    PersistentNotification, ServiceWorkerAnswer,
    ServiceWorkerClientInfo, ServiceWorkerClientType, ServiceWorkerError, ServiceWorkerEvent,
    ServiceWorkerFrameType, ServiceWorkerInfo, ServiceWorkerMessage, ServiceWorkerMessageSource,
    ServiceWorkerNumber, ServiceWorkerRegistrationInfo, ServiceWorkerState, ServiceWorkerType,
    ToServiceWorker, UpdateViaCache,
};
use servo_constellation_traits::StructuredSerializedData;
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::event_loop::EventLoop;
use crate::service_worker_disk::{Disk, Key, SavedRegistration, SavedWorker, scripts_of};

/// How long a worker stays without work.
const IDLE: Duration = Duration::from_secs(30);
/// The same if there is no page that could need it.
const IDLE_ALONE: Duration = Duration::from_secs(5);
/// How long the script may take to run for the first time.
const MOST_START: Duration = Duration::from_secs(20);
/// How long an event may take, with everything that `waitUntil` was given.
const MOST_EVENT: Duration = Duration::from_secs(300);
/// How long the answer to a page may take. The network gets its turn then.
const MOST_NAVIGATION: Duration = Duration::from_secs(25);
/// A worker that works is asked this often whether it still listens, and has that long to say so.
const PING: Duration = Duration::from_secs(5);
const MOST_SILENCE: Duration = Duration::from_secs(15);
/// How long a worker that has not started or has hung is left out.
const LEFT_OUT: Duration = Duration::from_secs(60);
/// How long a worker may take to end by itself.
const MOST_END: Duration = Duration::from_secs(10);
/// How long after a page has begun to load an update is looked for.
const UPDATE_DELAY: Duration = Duration::from_secs(1);
/// After this long, scripts do not come from the HTTP cache, whatever `updateViaCache` says.
const MOST_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a worker can show a window after a click on a notification.
const WINDOW_TIME: Duration = Duration::from_secs(10);
/// For each origin. Whoever shows them has a lower limit, above which the oldest ones go.
const MOST_NOTIFICATIONS: usize = 100;
/// How large the data of a notification can be.
const MOST_NOTIFICATION_DATA: usize = 1 << 20;

const MOST_REGISTRATIONS: usize = 200;
const MOST_JOBS: usize = 1_000;
/// Messages for a page that has not asked for them yet.
const MOST_KEPT_MESSAGES: usize = 100;

/// A page, as far as it matters here.
pub(crate) struct Page {
    pub(crate) id: PipelineId,
    pub(crate) frame: BrowsingContextId,
    /// Whose workers it can have. `None` for pages without an origin.
    pub(crate) partition: Option<Partition>,
    pub(crate) place: FramePlace,
    pub(crate) url: ServoUrl,
    pub(crate) frame_type: ServiceWorkerFrameType,
    pub(crate) is_visible: bool,
    pub(crate) is_focused: bool,
    /// Whether it is only kept for the button Back.
    pub(crate) is_left: bool,
    pub(crate) event_loop: Rc<EventLoop>,
}

/// The rest of the constellation.
pub(crate) trait World {
    fn pages(&self) -> Vec<Page>;
    fn page(&self, id: PipelineId) -> Option<Page>;
    /// Answers with [`ToWorkers::Script`].
    fn load_script(&self, is_private: bool, number: u64, question: ScriptQuestion);
    fn navigate(&mut self, page: PipelineId, origin: &ImmutableOrigin, url: ServoUrl);
    /// A process for a worker of this kind, when no page could share its own. It ends when nobody has
    /// it any longer.
    fn start_process(
        &mut self,
        partition: &Partition,
        place: &FramePlace,
        url: &ServoUrl,
    ) -> Option<Rc<EventLoop>>;
    fn tell_embedder(&self, message: EmbedderMsg);
    /// The process is about to get this message, and may use the ports in it.
    fn give_ports(&mut self, data: &StructuredSerializedData, process: ScriptEventLoopId);
    /// Shows the tab of this page to the user.
    fn focus(&self, page: PipelineId);
    /// Frees what this run of a worker had.
    fn worker_has_ended(&mut self, worker: PipelineId);
    fn is_online(&self) -> bool;
}

struct Worker {
    id: ServiceWorkerId,
    /// Its name on the disk.
    key: Key,
    registration: ServiceWorkerRegistrationId,
    script_url: ServoUrl,
    kind: ServiceWorkerType,
    state: ServiceWorkerState,
    scripts: Arc<Mutex<Scripts>>,
    policies: HeaderMap,
    /// What an update is compared with.
    hashes: HashMap<ServoUrl, u64>,
    handles_fetch: bool,
    /// See [`StoredScript::is_from_internet`].
    is_from_internet: bool,
    skips_waiting: bool,
    /// Until when it is left out.
    is_bad_until: Option<Instant>,
}

impl Worker {
    fn info(&self) -> ServiceWorkerInfo {
        ServiceWorkerInfo {
            id: self.id,
            script_url: self.script_url.clone(),
            state: self.state,
        }
    }

    fn hash_scripts(&mut self) {
        let scripts = self.scripts.lock();
        let all = scripts.by_url.values();
        self.hashes = all.map(|script| (script.url.clone(), hash(&script.body))).collect();
    }

    fn saved(&self) -> SavedWorker {
        let hashes = self.hashes.iter();
        SavedWorker {
            key: self.key,
            script_url: self.script_url.to_string(),
            is_module: self.kind == ServiceWorkerType::Module,
            handles_fetch: self.handles_fetch,
            policies: tables::WireHeaders::new(&self.policies).0,
            hashes: hashes.map(|(url, hash)| (url.to_string(), *hash)).collect(),
            is_from_internet: self.is_from_internet,
        }
    }
}

fn hash(body: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    hasher.finish()
}

struct Registration {
    id: ServiceWorkerRegistrationId,
    key: Key,
    partition: Partition,
    place: FramePlace,
    scope: ServoUrl,
    update_via_cache: UpdateViaCache,
    installing: Option<ServiceWorkerId>,
    waiting: Option<ServiceWorkerId>,
    active: Option<ServiceWorkerId>,
    has_preload: bool,
    preload_header: Vec<u8>,
    /// It is only there for its last pages.
    is_unregistered: bool,
    is_saved: bool,
    /// When an update is to be looked for.
    update_at: Option<Instant>,
    updated: Option<Instant>,
    /// Requests that wait until the worker is activated.
    waiting_questions: Vec<Box<FetchQuestion>>,
}

impl Registration {
    fn newest(&self) -> Option<ServiceWorkerId> {
        self.installing.or(self.waiting).or(self.active)
    }

    fn workers(&self) -> impl Iterator<Item = ServiceWorkerId> + use<> {
        [self.installing, self.waiting, self.active].into_iter().flatten()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum JobKind {
    Register {
        script_url: ServoUrl,
        kind: ServiceWorkerType,
        update_via_cache: UpdateViaCache,
        referrer: Option<ServoUrl>,
    },
    Update,
    Unregister,
}

/// Who gets the answer to a question.
type Asker = (PipelineId, ServiceWorkerNumber);

struct Job {
    kind: JobKind,
    /// Only for new registrations.
    place: FramePlace,
    askers: Vec<Asker>,
    /// Nobody can join it once its answer is out.
    is_answered: bool,
    stage: Stage,
}

enum Stage {
    Queued,
    Loading {
        registration: ServiceWorkerRegistrationId,
        script_url: ServoUrl,
        kind: ServiceWorkerType,
    },
    /// The script is the same. What it imports may not be.
    Comparing {
        registration: ServiceWorkerRegistrationId,
        script: Box<StoredScript>,
        kind: ServiceWorkerType,
        left: HashMap<u64, u64>,
    },
    Starting(ServiceWorkerId),
    Installing(ServiceWorkerId),
}

/// Jobs for the same scope come one after the other.
type JobKey = (Partition, ServoUrl);

#[derive(Clone, Copy, Debug, PartialEq)]
enum EventKind {
    Install,
    Activate,
    Message,
    Fetch,
    Notification,
    Push,
}

/// A worker that runs.
struct Run {
    worker: ServiceWorkerId,
    partition: Partition,
    event_loop: Rc<EventLoop>,
    sender: GenericSender<ToServiceWorker>,
    has_started: bool,
    started: Instant,
    events: HashMap<u64, (EventKind, Instant)>,
    /// When it had something to do last.
    worked: Instant,
    heard: Instant,
    /// The question whether it still listens, and when it was asked.
    ping: Option<(u64, Instant)>,
    /// When to see whether it is idle, if that is later than the shortest time.
    look_at: Option<Instant>,
    /// When it was told to end.
    stopped: Option<Instant>,
    /// Until when it can show the user a window, once. Only after a click on a notification.
    may_show_window: Option<Instant>,
}

/// A notification that the user can see, or is about to.
struct Notice {
    registration: ServiceWorkerRegistrationId,
    notification: PersistentNotification,
    /// Who waits until it is there.
    asker: Option<Asker>,
}

/// A request that a worker has.
struct Question {
    run: PipelineId,
    is_navigation: bool,
    asked: Instant,
    answer: Option<oneshot::Sender<HandledFetch>>,
    parts: Option<mpsc::UnboundedSender<Result<Option<Vec<u8>>, ()>>>,
}

#[derive(Default)]
pub(crate) struct ServiceWorkers {
    folder: Option<PathBuf>,
    disk: Disk,
    registrations: HashMap<ServiceWorkerRegistrationId, Registration>,
    workers: HashMap<ServiceWorkerId, Worker>,
    jobs: HashMap<JobKey, VecDeque<Job>>,
    /// The scripts that are being loaded.
    loads: HashMap<u64, JobKey>,
    runs: HashMap<PipelineId, Run>,
    questions: HashMap<u64, Question>,
    /// The answers of the network to pages whose question has to wait.
    preloads: HashMap<u64, Option<Box<WireResponse>>>,
    connections: HashMap<PipelineId, (Partition, GenericCallback<ServiceWorkerEvent>)>,
    kept_messages: HashMap<PipelineId, Vec<ServiceWorkerEvent>>,
    /// Also the origin, as a page that is sent on to another one has to look like a new one there.
    client_ids: HashMap<PipelineId, (String, Option<ImmutableOrigin>)>,
    /// The workers that have sent a page to another address, with the frame and the page.
    navigations: Vec<(Asker, BrowsingContextId, Option<PipelineId>)>,
    /// The workers that wait for a new tab.
    openings: HashMap<u64, Asker>,
    /// The scripts that wait for the browser's answer about push messages.
    push_askers: HashMap<u64, Asker>,
    /// Push messages that workers are busy with, by the number of the event.
    pushes: HashMap<u64, Box<dyn FnOnce(bool) + Send>>,
    /// Those that came before the registrations.
    early_pushes: Vec<PushMessage>,
    /// The oldest first.
    notices: Vec<Notice>,
    /// Who waits for `navigator.serviceWorker.ready`.
    ready: Vec<Asker>,
    idle: Option<Duration>,
}

type Answer = Result<ServiceWorkerAnswer, ServiceWorkerError>;

/// Only sites in tabs of their own, as it is the site in the address bar that the user trusts.
fn can_have_push((key, is_private): &Partition) -> bool {
    key.tab_site.is_none() && !is_private
}

fn type_error(text: &str) -> ServiceWorkerError {
    ServiceWorkerError::Type(text.to_owned())
}

fn security_error(text: &str) -> ServiceWorkerError {
    ServiceWorkerError::Security(text.to_owned())
}

fn invalid_state(text: &str) -> ServiceWorkerError {
    ServiceWorkerError::InvalidState(text.to_owned())
}

/// What script gets for the failures of the network code.
fn script_error(failure: ScriptFailure, is_update: bool) -> ServiceWorkerError {
    match failure {
        ScriptFailure::Redirect if is_update => type_error("The script leads to another address"),
        ScriptFailure::Redirect => security_error("The script leads to another address"),
        ScriptFailure::Security => {
            security_error("The script has the wrong type")
        },
        ScriptFailure::Network | ScriptFailure::Gone => type_error("The script could not be loaded"),
    }
}

/// Steps 1 to 8 of <https://w3c.github.io/ServiceWorker/#start-register-algorithm> and 1 to 3 of
/// <https://w3c.github.io/ServiceWorker/#register-algorithm>. The page's process does them too, but
/// may lie.
fn check_addresses(
    origin: &ImmutableOrigin,
    script: &ServoUrl,
    scope: &ServoUrl,
) -> Result<(), ServiceWorkerError> {
    for url in [script, scope] {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(type_error("The address is not one of the web"));
        }
        let path = url.path().to_ascii_lowercase();
        if path.contains("%2f") || path.contains("%5c") {
            return Err(type_error("The address has an escaped slash"));
        }
        if url.origin() != *origin {
            return Err(security_error("The address is of another origin"));
        }
    }
    if !origin.is_potentially_trustworthy() {
        return Err(security_error("The page is not secure"));
    }
    Ok(())
}

/// Whether the script may have this scope: that of its own folder, or what the server allows.
fn is_scope_allowed(script: &StoredScript, scope: &ServoUrl) -> bool {
    let allowed = match script.headers.get("service-worker-allowed") {
        Some(allowed) => std::str::from_utf8(allowed).ok(),
        None => Some("./"),
    };
    let most = allowed.and_then(|allowed| script.url.join(allowed).ok());
    most.is_some_and(|most| {
        most.origin() == script.url.origin() && scope.path().starts_with(most.path())
    })
}

/// The policies that a worker has from the headers of its script.
fn policy_container(url: &ServoUrl, headers: &HeaderMap) -> PolicyContainer {
    let mut policies = vec![];
    for (name, disposition) in [
        ("content-security-policy", PolicyDisposition::Enforce),
        ("content-security-policy-report-only", PolicyDisposition::Report),
    ] {
        for value in headers.get_all(name) {
            if let Ok(value) = value.to_str() {
                policies.extend(CspList::parse(value, PolicySource::Header, disposition).0);
            }
        }
    }
    PolicyContainer {
        csp_list: (!policies.is_empty()).then_some(CspList(policies)),
        embedder_policy: EmbedderPolicy::from_response(url, headers),
        referrer_policy: ReferrerPolicy::parse_header_for_response(&Some(Serde(headers.clone()))),
    }
}

fn policies_of(headers: &HeaderMap) -> HeaderMap {
    let mut policies = HeaderMap::new();
    for name in [
        "content-security-policy",
        "content-security-policy-report-only",
        "cross-origin-embedder-policy",
        "referrer-policy",
    ] {
        for value in headers.get_all(name) {
            policies.append(name, value.clone());
        }
    }
    policies
}

impl ServiceWorkers {
    /// `folder` is where registrations are kept, if they are.
    pub(crate) fn new(folder: Option<PathBuf>) -> Self {
        let idle = std::env::var("SANDERLING_WORKER_IDLE_MS").ok();
        Self {
            disk: Disk::open(folder.clone()),
            folder,
            idle: idle.and_then(|time| time.parse().ok()).map(Duration::from_millis),
            ..Self::default()
        }
    }

    /// Whether nothing has to be done for pages that come and go.
    fn is_empty(&self) -> bool {
        self.registrations.is_empty() && self.connections.is_empty() && self.runs.is_empty()
    }

    /// The process that has this run of a worker.
    pub(crate) fn event_loop_of(&self, worker: PipelineId) -> Option<&Rc<EventLoop>> {
        self.runs.get(&worker).map(|run| &run.event_loop)
    }

    fn info(&self, id: ServiceWorkerRegistrationId) -> Option<ServiceWorkerRegistrationInfo> {
        let registration = self.registrations.get(&id)?;
        let worker = |id: Option<_>| Some(self.workers.get(&id?)?.info());
        Some(ServiceWorkerRegistrationInfo {
            id,
            scope: registration.scope.clone(),
            update_via_cache: registration.update_via_cache,
            installing: worker(registration.installing),
            waiting: worker(registration.waiting),
            active: worker(registration.active),
        })
    }

    fn find_scope(&self, partition: &Partition, scope: &ServoUrl) -> Option<&Registration> {
        self.registrations.values().find(|registration| {
            !registration.is_unregistered &&
                registration.scope == *scope &&
                registration.partition == *partition
        })
    }

    /// <https://w3c.github.io/ServiceWorker/#scope-match-algorithm>
    fn find_for(&self, partition: &Partition, url: &ServoUrl) -> Option<&Registration> {
        let all = self.registrations.values().filter(|registration| {
            !registration.is_unregistered &&
                registration.partition == *partition &&
                scope_matches(&registration.scope, url)
        });
        all.max_by_key(|registration| registration.scope.as_str().len())
    }

    /// The registration, if it is one that this partition can have a handle to.
    fn own(
        &mut self,
        partition: &Partition,
        id: ServiceWorkerRegistrationId,
    ) -> Option<&mut Registration> {
        let registration = self.registrations.get_mut(&id);
        registration.filter(|registration| registration.partition == *partition)
    }

    /// The registration of a worker that runs.
    fn registration_of(&self, run: PipelineId) -> Option<&Registration> {
        let worker = self.workers.get(&self.runs.get(&run)?.worker)?;
        self.registrations.get(&worker.registration)
    }

    // What others hear.

    fn tell(&self, whom: PipelineId, event: ServiceWorkerEvent) {
        if let Some(run) = self.runs.get(&whom) {
            let _ = run.sender.send(ToServiceWorker::Event(event));
        } else if let Some((_, callback)) = self.connections.get(&whom) {
            let _ = callback.send(event);
        }
    }

    fn answer(&self, (whom, number): Asker, answer: Answer) {
        self.tell(whom, ServiceWorkerEvent::Answer(number, answer));
    }

    fn tell_all(&self, partition: &Partition, event: impl Fn() -> ServiceWorkerEvent) {
        let pages = self.connections.iter();
        let pages = pages.filter(|(_, (of, _))| of == partition).map(|(page, _)| *page);
        let runs = self.runs.iter().filter(|(_, run)| run.partition == *partition);
        for whom in pages.chain(runs.map(|(run, _)| *run)) {
            self.tell(whom, event());
        }
    }

    fn tell_changed(&self, id: ServiceWorkerRegistrationId) {
        if let Some(info) = self.info(id) {
            let partition = &self.registrations[&id].partition;
            self.tell_all(partition, || ServiceWorkerEvent::Changed(info.clone()));
        }
    }

    fn set_state(&mut self, id: ServiceWorkerId, state: ServiceWorkerState) {
        let Some(worker) = self.workers.get_mut(&id) else {
            return;
        };
        worker.state = state;
        let Some(registration) = self.registrations.get(&worker.registration) else {
            return;
        };
        let partition = registration.partition.clone();
        self.tell_all(&partition, || ServiceWorkerEvent::StateChanged(id, state));
    }

    // What the network code knows.

    fn note_active(&self, partition: &Partition) {
        let all = self.registrations.values().filter(|registration| {
            registration.partition == *partition && !registration.is_unregistered
        });
        let active = all.filter_map(|registration| self.active(registration));
        tables::set_active(partition, active.collect());
    }

    fn active(&self, registration: &Registration) -> Option<Active> {
        let worker = self.workers.get(&registration.active?)?;
        Some(Active {
            registration: registration.id,
            worker: worker.id,
            scope: registration.scope.clone(),
            handles_fetch: worker.handles_fetch,
            is_from_internet: worker.is_from_internet,
            preload: registration.has_preload.then(|| registration.preload_header.clone()),
        })
    }

    fn save(&mut self, id: ServiceWorkerRegistrationId) {
        let Some(registration) = self.registrations.get_mut(&id) else {
            return;
        };
        if registration.partition.1 || registration.is_unregistered {
            return;
        }
        let worker = |id: Option<_>| self.workers.get(&id?).map(Worker::saved);
        let saved = SavedRegistration {
            origin: registration.partition.0.origin.ascii_serialization().into_owned(),
            tab_site: registration.partition.0.tab_site.clone(),
            top: registration.place.top.ascii_serialization().into_owned(),
            scope: registration.scope.to_string(),
            update_via_cache: match registration.update_via_cache {
                UpdateViaCache::Imports => 0,
                UpdateViaCache::All => 1,
                UpdateViaCache::None => 2,
            },
            has_preload: registration.has_preload,
            preload_header: registration.preload_header.clone(),
            waiting: worker(registration.waiting),
            active: worker(registration.active),
        };
        if saved.waiting.is_none() && saved.active.is_none() {
            if std::mem::take(&mut registration.is_saved) {
                self.disk.remove(registration.key);
            }
            return;
        }
        registration.is_saved = true;
        self.disk.save(registration.key, saved);
    }

    fn load(&mut self) {
        for (key, saved) in self.disk.take_loaded() {
            if self.restore(key, saved).is_none() {
                self.disk.remove(key);
            }
        }
        let partitions: HashSet<_> = (self.registrations.values())
            .map(|registration| registration.partition.clone())
            .collect();
        partitions.iter().for_each(|partition| self.note_active(partition));
        tables::set_loading(false);
    }

    fn restore(&mut self, key: Key, saved: SavedRegistration) -> Option<()> {
        let origin = ServoUrl::parse(&saved.origin).ok()?.origin();
        let place = FramePlace {
            top: ServoUrl::parse(&saved.top).ok()?.origin(),
            is_foreign: saved.tab_site.is_some(),
        };
        let partition = (StorageKey::new(&origin, &place)?, false);
        let scope = ServoUrl::parse(&saved.scope).ok()?;
        if partition.0.tab_site != saved.tab_site || scope.origin() != origin {
            return None;
        }
        // A page can have been faster.
        if self.find_scope(&partition, &scope).is_some() {
            return None;
        }
        let id = ServiceWorkerRegistrationId::new();
        let mut add = |saved: SavedWorker, state| {
            let hashes = saved.hashes.into_iter();
            let hashes = hashes.map(|(url, hash)| Some((ServoUrl::parse(&url).ok()?, hash)));
            let worker = Worker {
                id: ServiceWorkerId::new(),
                key: saved.key,
                registration: id,
                script_url: ServoUrl::parse(&saved.script_url).ok()?,
                kind: match saved.is_module {
                    true => ServiceWorkerType::Module,
                    false => ServiceWorkerType::Classic,
                },
                state,
                scripts: scripts_of(self.folder.clone(), saved.key),
                policies: tables::WireHeaders(saved.policies).to_map(),
                hashes: hashes.collect::<Option<_>>()?,
                handles_fetch: saved.handles_fetch,
                is_from_internet: saved.is_from_internet,
                skips_waiting: false,
                is_bad_until: None,
            };
            let id = worker.id;
            self.workers.insert(id, worker);
            Some(id)
        };
        let active = saved.active.and_then(|saved| add(saved, ServiceWorkerState::Activated));
        let waiting = saved.waiting.and_then(|saved| add(saved, ServiceWorkerState::Installed));
        if active.or(waiting).is_none() {
            return None;
        }
        self.registrations.insert(
            id,
            Registration {
                id,
                key,
                partition,
                place,
                scope,
                update_via_cache: match saved.update_via_cache {
                    0 => UpdateViaCache::Imports,
                    1 => UpdateViaCache::All,
                    _ => UpdateViaCache::None,
                },
                installing: None,
                waiting,
                active,
                has_preload: saved.has_preload,
                preload_header: saved.preload_header,
                is_unregistered: false,
                is_saved: true,
                update_at: None,
                updated: None,
                waiting_questions: vec![],
            },
        );
        Some(())
    }

    // Workers that run.

    fn run_of(&self, worker: ServiceWorkerId) -> Option<PipelineId> {
        let mut runs = self.runs.iter();
        let run = runs.find(|(_, run)| run.worker == worker && run.stopped.is_none());
        run.map(|(run, _)| *run)
    }

    /// Starts the worker, unless it runs. `near` is a process that could have it.
    fn start(
        &mut self,
        world: &impl World,
        id: ServiceWorkerId,
        near: Option<&Rc<EventLoop>>,
    ) -> Option<PipelineId> {
        if let Some(run) = self.run_of(id) {
            return Some(run);
        }
        let worker = self.workers.get(&id)?;
        let now = Instant::now();
        if worker.is_bad_until.is_some_and(|until| until > now) {
            return None;
        }
        let registration = self.registrations.get(&worker.registration)?;
        let partition = registration.partition.clone();
        let origin = partition.0.origin.clone();
        let event_loop = near.filter(|near| near.can_have(&origin)).cloned().or_else(|| {
            let pages = world.pages().into_iter();
            let own = pages.filter(|page| page.partition.as_ref() == Some(&partition));
            let best = own.min_by_key(|page| page.is_left)?;
            best.event_loop.can_have(&origin).then_some(best.event_loop)
        })?;
        let (sender, receiver) = generic_channel::channel()?;
        let pipeline = PipelineId::new();
        let new = NewServiceWorker {
            pipeline,
            webview: TEST_WEBVIEW_ID,
            worker: worker.info(),
            kind: worker.kind,
            registration: self.info(registration.id)?,
            origin: origin.clone(),
            frame_place: registration.place.clone(),
            privacy_control: page_policies::settle_privacy_control(pipeline, None),
            policy_container: policy_container(&worker.script_url, &worker.policies),
            is_online: world.is_online(),
            receiver,
        };
        // The network code and the gateway have to know it before the process can ask for anything.
        tables::set_running(
            pipeline,
            Running {
                origin,
                place: registration.place.clone(),
                scripts: worker.scripts.clone(),
                may_be_cached: self.may_be_cached(registration, false),
                is_from_internet: worker.is_from_internet,
            },
        );
        event_loop.add_worker(pipeline);
        let message = ScriptThreadMessage::RunServiceWorker(Box::new(new));
        if let Err(error) = event_loop.send(message) {
            warn!("Could not start a service worker: {error}");
            event_loop.remove_worker(pipeline);
            tables::forget(pipeline);
            page_policies::forget(pipeline);
            return None;
        }
        let run = Run {
            worker: id,
            partition,
            event_loop,
            sender,
            has_started: false,
            started: now,
            events: HashMap::new(),
            worked: now,
            heard: now,
            ping: None,
            look_at: None,
            stopped: None,
            may_show_window: None,
        };
        self.runs.insert(pipeline, run);
        Some(pipeline)
    }

    /// Whether scripts may come from the HTTP cache.
    fn may_be_cached(&self, registration: &Registration, is_main: bool) -> bool {
        let is_fresh = registration.updated.is_none_or(|updated| updated.elapsed() < MOST_AGE);
        // `register` counts before the registration has changed.
        let key = (registration.partition.clone(), registration.scope.clone());
        let update_via_cache = match self.jobs.get(&key).and_then(VecDeque::front) {
            Some(Job {
                kind: JobKind::Register {
                    update_via_cache, ..
                },
                ..
            }) => *update_via_cache,
            _ => registration.update_via_cache,
        };
        is_fresh &&
            match update_via_cache {
                UpdateViaCache::All => true,
                UpdateViaCache::Imports => !is_main,
                UpdateViaCache::None => false,
            }
    }

    /// Gives a worker something to do.
    fn begin(
        &mut self,
        run: PipelineId,
        number: u64,
        kind: EventKind,
        message: ToServiceWorker,
    ) -> bool {
        let Some(run) = self.runs.get_mut(&run) else {
            return false;
        };
        let now = Instant::now();
        if run.events.is_empty() {
            // It has not been asked until now.
            run.heard = now;
        }
        run.worked = now;
        run.look_at = None;
        run.events.insert(number, (kind, now));
        run.sender.send(message).is_ok()
    }

    /// Ends this run at once, whatever the worker does, or notes that it has ended.
    fn end(&mut self, world: &mut impl World, id: PipelineId) {
        let Some(run) = self.runs.remove(&id) else {
            return;
        };
        // Without an answer, requests go to the network.
        self.questions.retain(|_, question| question.run != id);
        if let Some(worker) = self.workers.get(&run.worker) {
            worker.scripts.lock().unload();
        }
        tables::forget(id);
        page_policies::forget(id);
        tables::let_go_all_of(id);
        run.event_loop.remove_worker(id);
        world.worker_has_ended(id);
        let Run {
            worker,
            events,
            has_started,
            ..
        } = run;
        if !has_started {
            self.has_started(world, worker, false, false);
        }
        for (number, (kind, _)) in events {
            self.push_is_done(number);
            self.event_is_done(world, worker, kind, false);
        }
    }

    fn end_worker(&mut self, world: &mut impl World, worker: ServiceWorkerId) {
        let runs: Vec<_> = (self.runs.iter())
            .filter(|(_, run)| run.worker == worker)
            .map(|(id, _)| *id)
            .collect();
        for run in runs {
            self.end(world, run);
        }
    }

    /// Ends the workers that have nothing to do, so that they start anew with what the user has
    /// chosen about Global Privacy Control. The others stay with what they began with until they are
    /// done, as pages do.
    pub(crate) fn end_idle(&mut self, world: &mut impl World) {
        let runs: Vec<_> = (self.runs.iter())
            .filter(|(_, run)| run.has_started && run.events.is_empty())
            .map(|(id, _)| *id)
            .collect();
        for run in runs {
            self.end(world, run);
        }
    }

    /// The worker has hung, or did not start in time.
    fn end_bad(&mut self, world: &mut impl World, run: PipelineId) {
        if let Some(run) = self.runs.get(&run) &&
            let Some(worker) = self.workers.get_mut(&run.worker)
        {
            worker.is_bad_until = Some(Instant::now() + LEFT_OUT);
        }
        self.end(world, run);
    }

    /// Nobody can get at this worker any longer.
    fn make_redundant(&mut self, world: &mut impl World, id: ServiceWorkerId) {
        self.set_state(id, ServiceWorkerState::Redundant);
        self.end_worker(world, id);
        if let Some(worker) = self.workers.remove(&id) {
            self.disk.remove_scripts(worker.key);
        }
    }

    // Jobs.

    fn add_job(&mut self, world: &mut impl World, key: JobKey, mut job: Job) {
        let jobs = self.jobs.entry(key.clone()).or_default();
        if let Some(last) = jobs.back_mut() &&
            !last.is_answered &&
            is_same_job(&last.kind, &job.kind)
        {
            last.askers.append(&mut job.askers);
            return;
        }
        if jobs.len() >= MOST_JOBS {
            let error = ServiceWorkerError::Abort("There are too many jobs".to_owned());
            return job.askers.into_iter().for_each(|asker| self.answer(asker, Err(error.clone())));
        }
        jobs.push_back(job);
        self.run_job(world, key);
    }

    /// Begins the next job of this scope, if none is on its way.
    fn run_job(&mut self, world: &mut impl World, key: JobKey) {
        // A loop, as a page can add many that end at once.
        loop {
            let Some(jobs) = self.jobs.get(&key) else {
                return;
            };
            let Some(job) = jobs.front() else {
                self.jobs.remove(&key);
                return;
            };
            if !matches!(job.stage, Stage::Queued) {
                return;
            }
            let result = match job.kind.clone() {
                JobKind::Register {
                    script_url,
                    kind,
                    update_via_cache,
                    ..
                } => self.register(&key, script_url, kind, update_via_cache),
                JobKind::Update => self.update(&key),
                JobKind::Unregister => Err(Ok(self.unregister(world, &key))),
            };
            match result {
                Ok((registration, script_url, kind)) => {
                    return self.load_main(world, &key, registration, script_url, kind);
                },
                Err(answer) => self.finish_quietly(&key, answer),
            }
        }
    }

    /// Answers the current job of this scope, which may go on.
    fn answer_job(&mut self, key: &JobKey, answer: Answer) {
        let job = self.jobs.get_mut(key).and_then(VecDeque::front_mut);
        if let Some(job) = job &&
            !std::mem::replace(&mut job.is_answered, true)
        {
            for asker in std::mem::take(&mut job.askers) {
                self.answer(asker, answer.clone());
            }
        }
    }

    fn finish_quietly(&mut self, key: &JobKey, answer: Answer) {
        self.answer_job(key, answer);
        if let Some(jobs) = self.jobs.get_mut(key) {
            jobs.pop_front();
        }
    }

    fn finish(&mut self, world: &mut impl World, key: &JobKey, answer: Answer) {
        self.finish_quietly(key, answer);
        self.run_job(world, key.clone());
    }

    /// An update has failed. A registration that never had a worker goes with it.
    fn fail(&mut self, world: &mut impl World, key: &JobKey, error: ServiceWorkerError) {
        let registration = self.find_scope(&key.0, &key.1);
        if let Some(registration) = registration &&
            registration.newest().is_none()
        {
            let id = registration.id;
            self.clear(world, id);
        }
        self.finish(world, key, Err(error));
    }

    /// <https://w3c.github.io/ServiceWorker/#register-algorithm>. What comes back is either what to
    /// load or the answer.
    fn register(
        &mut self,
        key: &JobKey,
        script_url: ServoUrl,
        kind: ServiceWorkerType,
        update_via_cache: UpdateViaCache,
    ) -> Result<(ServiceWorkerRegistrationId, ServoUrl, ServiceWorkerType), Answer> {
        if let Some(registration) = self.find_scope(&key.0, &key.1) {
            let id = registration.id;
            let newest = registration.newest().and_then(|newest| self.workers.get(&newest));
            if newest.is_some_and(|newest| {
                newest.script_url == script_url &&
                    newest.kind == kind &&
                    registration.update_via_cache == update_via_cache
            }) {
                return Err(self.registration_answer(id));
            }
            return Ok((id, script_url, kind));
        }
        let own = self.registrations.values().filter(|other| other.partition == key.0);
        if own.count() >= MOST_REGISTRATIONS {
            return Err(Err(type_error("There are too many registrations")));
        }
        let id = ServiceWorkerRegistrationId::new();
        let place = self.jobs[key][0].place.clone();
        self.registrations.insert(
            id,
            Registration {
                id,
                key: Uuid::new_v4().as_u128(),
                partition: key.0.clone(),
                place,
                scope: key.1.clone(),
                update_via_cache,
                installing: None,
                waiting: None,
                active: None,
                has_preload: false,
                preload_header: b"true".to_vec(),
                is_unregistered: false,
                is_saved: false,
                update_at: None,
                updated: None,
                waiting_questions: vec![],
            },
        );
        Ok((id, script_url, kind))
    }

    fn registration_answer(&self, id: ServiceWorkerRegistrationId) -> Answer {
        match self.info(id) {
            Some(info) => Ok(ServiceWorkerAnswer::Registration(info)),
            None => Err(type_error("There is no such registration")),
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#update-algorithm>, up to loading the script.
    fn update(
        &mut self,
        key: &JobKey,
    ) -> Result<(ServiceWorkerRegistrationId, ServoUrl, ServiceWorkerType), Answer> {
        let registration = self.find_scope(&key.0, &key.1);
        let newest = registration.and_then(|registration| {
            let worker = self.workers.get(&registration.newest()?)?;
            Some((registration.id, worker.script_url.clone(), worker.kind))
        });
        newest.ok_or_else(|| Err(type_error("There is no worker to update")))
    }

    fn load_main(
        &mut self,
        world: &mut impl World,
        key: &JobKey,
        id: ServiceWorkerRegistrationId,
        script_url: ServoUrl,
        kind: ServiceWorkerType,
    ) {
        let registration = &self.registrations[&id];
        let referrer = match &self.jobs[key][0].kind {
            JobKind::Register { referrer, .. } => referrer.clone(),
            _ => None,
        };
        let question = ScriptQuestion {
            url: script_url.clone(),
            is_main: true,
            is_module: kind == ServiceWorkerType::Module,
            origin: key.0.0.origin.clone(),
            place: registration.place.clone(),
            referrer: referrer.or_else(|| Some(script_url.clone())),
            may_be_cached: self.may_be_cached(registration, true),
        };
        let number = next_number();
        self.loads.insert(number, key.clone());
        if let Some(job) = self.jobs.get_mut(key).and_then(VecDeque::front_mut) {
            job.stage = Stage::Loading {
                registration: id,
                script_url,
                kind,
            };
        }
        world.load_script(key.0.1, number, question);
    }

    fn script_has_come(
        &mut self,
        world: &mut impl World,
        number: u64,
        result: Result<StoredScript, ScriptFailure>,
    ) {
        let Some(key) = self.loads.remove(&number) else {
            return;
        };
        let Some(job) = self.jobs.get_mut(&key).and_then(VecDeque::front_mut) else {
            return;
        };
        let is_update = matches!(job.kind, JobKind::Update);
        match &mut job.stage {
            Stage::Loading {
                registration,
                script_url,
                kind,
            } => {
                let (id, script_url, kind) = (*registration, script_url.clone(), *kind);
                match result {
                    Err(failure) => self.fail(world, &key, script_error(failure, is_update)),
                    Ok(script) => self.compare(world, &key, id, script_url, kind, script),
                }
            },
            Stage::Comparing {
                registration,
                script,
                kind,
                left,
            } => {
                let Some(hash_before) = left.remove(&number) else {
                    return;
                };
                // One that cannot be had now says nothing about the worker.
                let is_new = result.is_ok_and(|script| hash(&script.body) != hash_before);
                let (id, kind) = (*registration, *kind);
                if is_new {
                    let script = (**script).clone();
                    self.loads.retain(|_, of| *of != key);
                    self.install(world, &key, id, kind, script);
                } else if left.is_empty() {
                    self.is_up_to_date(world, &key, id);
                }
            },
            _ => {},
        }
    }

    fn is_up_to_date(
        &mut self,
        world: &mut impl World,
        key: &JobKey,
        id: ServiceWorkerRegistrationId,
    ) {
        self.set_update_via_cache(key, id);
        let answer = self.registration_answer(id);
        self.finish(world, key, answer);
        self.try_activate(world, id, None);
    }

    fn set_update_via_cache(&mut self, key: &JobKey, id: ServiceWorkerRegistrationId) {
        let job = self.jobs.get(key).and_then(VecDeque::front);
        let Some(registration) = self.registrations.get_mut(&id) else {
            return;
        };
        registration.updated = Some(Instant::now());
        if let Some(Job {
            kind: JobKind::Register {
                update_via_cache, ..
            },
            ..
        }) = job &&
            registration.update_via_cache != *update_via_cache
        {
            registration.update_via_cache = *update_via_cache;
            self.save(id);
            self.tell_changed(id);
        }
    }

    /// Whether the script is another one than that of the newest worker.
    fn compare(
        &mut self,
        world: &mut impl World,
        key: &JobKey,
        id: ServiceWorkerRegistrationId,
        script_url: ServoUrl,
        kind: ServiceWorkerType,
        script: StoredScript,
    ) {
        if !is_scope_allowed(&script, &key.1) {
            let error = security_error("The scope is not below the folder of the script");
            return self.fail(world, key, error);
        }
        let Some(registration) = self.registrations.get(&id) else {
            return self.fail(world, key, type_error("The registration is gone"));
        };
        let newest = registration.newest().and_then(|newest| self.workers.get(&newest));
        let same = newest.filter(|newest| {
            newest.script_url == script_url &&
                newest.kind == kind &&
                newest.hashes.get(&script.url) == Some(&hash(&script.body))
        });
        let Some(same) = same else {
            return self.install(world, key, id, kind, script);
        };
        let may_be_cached = self.may_be_cached(registration, false);
        let imports: Vec<_> = (same.hashes.iter())
            .filter(|(url, _)| **url != script.url)
            .map(|(url, hash)| {
                let question = ScriptQuestion {
                    url: url.clone(),
                    is_main: false,
                    is_module: kind == ServiceWorkerType::Module,
                    origin: key.0.0.origin.clone(),
                    place: registration.place.clone(),
                    referrer: Some(script_url.clone()),
                    may_be_cached,
                };
                (next_number(), question, *hash)
            })
            .collect();
        // One from before this was kept, or one that came from the local network at first.
        let same = same.id;
        if script.is_from_internet &&
            let Some(same) = self.workers.get_mut(&same) &&
            !std::mem::replace(&mut same.is_from_internet, true)
        {
            self.save(id);
            self.note_active(&key.0);
        }
        if imports.is_empty() {
            return self.is_up_to_date(world, key, id);
        }
        if let Some(job) = self.jobs.get_mut(key).and_then(VecDeque::front_mut) {
            job.stage = Stage::Comparing {
                registration: id,
                script: Box::new(script),
                kind,
                left: imports.iter().map(|(number, _, hash)| (*number, *hash)).collect(),
            };
        }
        for (number, question, _) in imports {
            self.loads.insert(number, key.clone());
            world.load_script(key.0.1, number, question);
        }
    }

    /// There is a new version. It has to run before anyone hears of it.
    fn install(
        &mut self,
        world: &mut impl World,
        key: &JobKey,
        id: ServiceWorkerRegistrationId,
        kind: ServiceWorkerType,
        script: StoredScript,
    ) {
        let worker = Worker {
            id: ServiceWorkerId::new(),
            key: Uuid::new_v4().as_u128(),
            registration: id,
            script_url: script.url.clone(),
            kind,
            state: ServiceWorkerState::Parsed,
            policies: policies_of(&script.headers.to_map()),
            is_from_internet: script.is_from_internet,
            scripts: Arc::new(Mutex::new(Scripts {
                is_installing: true,
                by_url: HashMap::from([(script.url.clone(), Arc::new(script))]),
                on_disk: None,
            })),
            hashes: HashMap::new(),
            handles_fetch: false,
            skips_waiting: false,
            is_bad_until: None,
        };
        let worker_id = worker.id;
        self.workers.insert(worker_id, worker);
        if let Some(job) = self.jobs.get_mut(key).and_then(VecDeque::front_mut) {
            job.stage = Stage::Starting(worker_id);
        }
        if self.start(world, worker_id, None).is_none() {
            self.workers.remove(&worker_id);
            self.fail(world, key, type_error("The worker could not be started"));
        }
    }

    fn job_of(&self, worker: ServiceWorkerId) -> Option<JobKey> {
        let registration = self.registrations.get(&self.workers.get(&worker)?.registration)?;
        let key = (registration.partition.clone(), registration.scope.clone());
        let job = self.jobs.get(&key)?.front()?;
        let is_its = matches!(&job.stage, Stage::Starting(id) | Stage::Installing(id) if *id == worker);
        is_its.then_some(key)
    }

    /// The script of the worker has run.
    fn has_started(
        &mut self,
        world: &mut impl World,
        id: ServiceWorkerId,
        is_fine: bool,
        handles_fetch: bool,
    ) {
        let Some(key) = self.job_of(id) else {
            return;
        };
        let worker = self.workers.get_mut(&id).expect("it has a job");
        if worker.state != ServiceWorkerState::Parsed {
            return;
        }
        let registration = worker.registration;
        if !is_fine {
            self.end_worker(world, id);
            self.workers.remove(&id);
            return self.fail(world, &key, type_error("The script has failed"));
        }
        worker.handles_fetch = handles_fetch;
        worker.state = ServiceWorkerState::Installing;
        self.set_update_via_cache(&key, registration);
        if let Some(job) = self.jobs.get_mut(&key).and_then(VecDeque::front_mut) {
            job.stage = Stage::Installing(id);
        }
        let Some(of) = self.registrations.get_mut(&registration) else {
            return;
        };
        of.installing = Some(id);
        // <https://w3c.github.io/ServiceWorker/#installation-algorithm>
        let answer = self.registration_answer(registration);
        self.answer_job(&key, answer);
        self.tell_changed(registration);
        self.tell_all(&key.0, || ServiceWorkerEvent::UpdateFound(registration));
        if let Some(run) = self.run_of(id) {
            let number = next_number();
            self.begin(run, number, EventKind::Install, ToServiceWorker::Install(number));
        }
    }

    fn event_is_done(
        &mut self,
        world: &mut impl World,
        worker: ServiceWorkerId,
        kind: EventKind,
        is_fine: bool,
    ) {
        let registration = self.workers.get(&worker).map(|worker| worker.registration);
        match kind {
            EventKind::Install => self.is_installed(world, worker, is_fine),
            EventKind::Activate => self.is_activated(world, worker),
            EventKind::Message |
            EventKind::Fetch |
            EventKind::Notification |
            EventKind::Push => {},
        }
        // A new version may only have waited for this.
        if let Some(registration) = registration {
            self.try_activate(world, registration, None);
        }
    }

    fn is_installed(&mut self, world: &mut impl World, id: ServiceWorkerId, is_fine: bool) {
        let Some(key) = self.job_of(id) else {
            return;
        };
        let worker = self.workers.get_mut(&id).expect("it has a job");
        let registration_id = worker.registration;
        let Some(registration) = self.registrations.get_mut(&registration_id) else {
            return;
        };
        registration.installing = None;
        if !is_fine {
            self.tell_changed(registration_id);
            self.make_redundant(world, id);
            return self.fail(world, &key, type_error("The worker could not be installed"));
        }
        worker.scripts.lock().is_installing = false;
        worker.hash_scripts();
        let before = registration.waiting.replace(id);
        if !key.0.1 {
            self.disk.save_scripts(worker.key, worker.scripts.clone());
        }
        self.tell_changed(registration_id);
        if let Some(before) = before {
            self.make_redundant(world, before);
        }
        self.set_state(id, ServiceWorkerState::Installed);
        self.save(registration_id);
        self.finish(world, &key, Ok(ServiceWorkerAnswer::Nothing));
    }

    /// The pages that a registration controls, except for those that are only kept.
    fn is_used(&self, world: &impl World, id: ServiceWorkerId) -> bool {
        let pages = tables::controlled_by(id).into_iter();
        pages.filter_map(|page| world.page(page)).any(|page| !page.is_left)
    }

    /// <https://w3c.github.io/ServiceWorker/#try-activate-algorithm> and
    /// <https://w3c.github.io/ServiceWorker/#activation-algorithm>
    fn try_activate(
        &mut self,
        world: &mut impl World,
        id: ServiceWorkerRegistrationId,
        near: Option<&Rc<EventLoop>>,
    ) {
        let Some(registration) = self.registrations.get(&id) else {
            return;
        };
        let Some(waiting) = registration.waiting else {
            return;
        };
        let active = registration.active;
        if let Some(active) = active {
            let is_activating = (self.workers.get(&active))
                .is_some_and(|worker| worker.state == ServiceWorkerState::Activating);
            let works = self.run_of(active).is_some_and(|run| !self.runs[&run].events.is_empty());
            let skips = (self.workers.get(&waiting)).is_some_and(|worker| worker.skips_waiting);
            if is_activating || works || !skips && self.is_used(world, active) {
                return;
            }
        }
        // Without a process that could have it, this waits for the next page.
        let Some(run) = self.start(world, waiting, near) else {
            return;
        };
        let partition = registration_partition(&self.registrations, id);
        let registration = self.registrations.get_mut(&id).expect("it was there");
        registration.waiting = None;
        registration.active = Some(waiting);
        let pages = active.map(tables::controlled_by).unwrap_or_default();
        self.tell_changed(id);
        if let Some(active) = active {
            self.make_redundant(world, active);
        }
        self.set_state(waiting, ServiceWorkerState::Activating);
        self.note_active(&partition);
        self.save(id);
        let registration = &self.registrations[&id];
        let controller = self.active(registration).map(|active| (partition.clone(), active));
        for page in pages {
            tables::set_controller(page, controller.clone());
            self.tell_of_controller(page);
        }
        let number = next_number();
        if !self.begin(run, number, EventKind::Activate, ToServiceWorker::Activate(number)) {
            self.end(world, run);
        }
        self.look_who_is_ready(world);
    }

    fn is_activated(&mut self, world: &mut impl World, id: ServiceWorkerId) {
        let Some(worker) = self.workers.get(&id) else {
            return;
        };
        if worker.state != ServiceWorkerState::Activating {
            return;
        }
        let registration = worker.registration;
        self.set_state(id, ServiceWorkerState::Activated);
        self.save(registration);
        let questions = (self.registrations.get_mut(&registration))
            .map(|registration| std::mem::take(&mut registration.waiting_questions));
        for question in questions.unwrap_or_default() {
            self.ask(world, question);
        }
    }

    fn controller_info(&self, page: PipelineId) -> Option<ServiceWorkerInfo> {
        let (_, active) = tables::controller(page)?;
        self.workers.get(&active.worker).map(Worker::info)
    }

    fn tell_of_controller(&self, page: PipelineId) {
        self.tell(page, ServiceWorkerEvent::ControllerChanged(self.controller_info(page)));
    }

    fn look_who_is_ready(&mut self, world: &impl World) {
        let askers = std::mem::take(&mut self.ready);
        for asker in askers {
            if !self.connections.contains_key(&asker.0) {
                continue;
            }
            let found = world.page(asker.0).and_then(|page| {
                let registration = self.find_for(page.partition.as_ref()?, &page.url)?;
                registration.active.map(|_| registration.id)
            });
            match found {
                Some(id) => self.answer(asker, self.registration_answer(id)),
                None => self.ready.push(asker),
            }
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#unregister-algorithm>
    fn unregister(&mut self, world: &mut impl World, key: &JobKey) -> ServiceWorkerAnswer {
        let Some(registration) = self.find_scope(&key.0, &key.1) else {
            return ServiceWorkerAnswer::Done(false);
        };
        let id = registration.id;
        self.forget_registration(world, id);
        self.clear_if_unused(world, id);
        ServiceWorkerAnswer::Done(true)
    }

    /// No page gets this registration from now on.
    fn forget_registration(&mut self, world: &impl World, id: ServiceWorkerRegistrationId) {
        let Some(registration) = self.registrations.get_mut(&id) else {
            return;
        };
        if !std::mem::replace(&mut registration.is_unregistered, true) &&
            can_have_push(&registration.partition)
        {
            let scope = registration.scope.clone();
            world.tell_embedder(EmbedderMsg::Push(scope, PushAct::Unsubscribe, None));
        }
        if std::mem::take(&mut registration.is_saved) {
            self.disk.remove(registration.key);
        }
        let partition = registration.partition.clone();
        self.note_active(&partition);
    }

    /// <https://w3c.github.io/ServiceWorker/#try-clear-registration-algorithm>
    fn clear_if_unused(&mut self, world: &mut impl World, id: ServiceWorkerRegistrationId) {
        let Some(registration) = self.registrations.get(&id) else {
            return;
        };
        let works = |worker| self.run_of(worker).is_some_and(|run| !self.runs[&run].events.is_empty());
        if registration.is_unregistered &&
            !registration.workers().any(|worker| self.is_used(world, worker) || works(worker))
        {
            self.clear(world, id);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#clear-registration-algorithm>
    fn clear(&mut self, world: &mut impl World, id: ServiceWorkerRegistrationId) {
        self.forget_registration(world, id);
        let Some(registration) = self.registrations.get_mut(&id) else {
            return;
        };
        let workers: Vec<_> = registration.workers().collect();
        registration.installing = None;
        registration.waiting = None;
        registration.active = None;
        self.tell_changed(id);
        for worker in workers {
            for page in tables::controlled_by(worker) {
                tables::set_controller(page, None);
                self.tell_of_controller(page);
            }
            self.make_redundant(world, worker);
        }
        self.registrations.remove(&id);
        self.notices.retain(|notice| {
            let stays = notice.registration != id;
            if !stays {
                world.tell_embedder(EmbedderMsg::CloseNotification(None, notice.notification.info.id));
            }
            stays
        });
    }

    // Notifications.

    /// <https://notifications.spec.whatwg.org/#dom-serviceworkerregistration-shownotification>
    fn show_notification(
        &mut self,
        world: &impl World,
        asker: Asker,
        partition: &Partition,
        registration: ServiceWorkerRegistrationId,
        notification: PersistentNotification,
        pictures: [Option<Arc<SharedRasterImage>>; 2],
    ) -> Result<(), ServiceWorkerError> {
        let of = self.own(partition, registration);
        if of.is_none_or(|of| of.active.is_none() || of.is_unregistered) {
            return Err(type_error("The registration has no active worker"));
        }
        let info = &notification.info;
        if notification.data.serialized.len() > MOST_NOTIFICATION_DATA ||
            info.actions.len() > MOST_NOTIFICATION_ACTIONS
        {
            return Err(type_error("The notification is too large"));
        }
        let own = self.notices.iter().filter(|notice| {
            (self.registrations.get(&notice.registration)).is_some_and(|of| of.partition == *partition)
        });
        if own.count() >= MOST_NOTIFICATIONS ||
            self.notices.iter().any(|notice| notice.notification.info.id == info.id)
        {
            return Err(type_error("There are too many notifications"));
        }
        let id = info.id;
        let events = GenericCallback::new(move |event| {
            if let Ok(event) = event {
                tables::tell(ToWorkers::Notification(id, event));
            }
        });
        let Ok(events) = events else {
            return Err(type_error("The notification could not be shown"));
        };
        let [icon, image] = pictures;
        let shown = embedder_traits::Notification {
            info: info.clone(),
            origin: partition.0.origin.clone(),
            icon,
            image,
            events,
        };
        self.notices.push(Notice {
            registration,
            notification,
            asker: Some(asker),
        });
        world.tell_embedder(EmbedderMsg::ShowNotification(None, Box::new(shown)));
        Ok(())
    }

    fn notification_event(
        &mut self,
        world: &mut impl World,
        id: NotificationId,
        event: NotificationEvent,
    ) {
        let mut notices = self.notices.iter();
        let Some(place) = notices.position(|notice| notice.notification.info.id == id) else {
            return;
        };
        let notice = &mut self.notices[place];
        let registration = notice.registration;
        match event {
            NotificationEvent::Shown => {
                let asker = notice.asker.take();
                let tag = notice.notification.info.tag.clone();
                // It has taken the place of this one, whose end may not be known here yet.
                if !tag.is_empty() {
                    self.notices.retain(|other| {
                        other.registration != registration ||
                            other.asker.is_some() ||
                            other.notification.info.id == id ||
                            other.notification.info.tag != tag
                    });
                }
                if let Some(asker) = asker {
                    self.answer(asker, Ok(ServiceWorkerAnswer::Done(true)));
                }
            },
            NotificationEvent::Refused => {
                if let Some(asker) = self.notices.remove(place).asker {
                    let error = type_error("The user has not allowed notifications");
                    self.answer(asker, Err(error));
                }
            },
            NotificationEvent::Clicked(action) => {
                let notification = notice.notification.clone();
                let action = action.and_then(|action| notification.info.actions.get(action));
                let name = action.map(|action| action.name.clone()).unwrap_or_default();
                let act = NotificationAct::Click(name);
                self.fire_notification_event(world, registration, notification, act);
            },
            NotificationEvent::Closed { by_user } => {
                let notice = self.notices.remove(place);
                if let Some(asker) = notice.asker {
                    self.answer(asker, Ok(ServiceWorkerAnswer::Done(true)));
                }
                if by_user {
                    let act = NotificationAct::Close;
                    self.fire_notification_event(world, registration, notice.notification, act);
                }
            },
        }
    }

    /// <https://notifications.spec.whatwg.org/#fire-a-service-worker-notification-event>
    fn fire_notification_event(
        &mut self,
        world: &mut impl World,
        registration: ServiceWorkerRegistrationId,
        notification: PersistentNotification,
        act: NotificationAct,
    ) {
        let Some(run) = self.start_alone(world, registration) else {
            return warn!("There is no service worker for the event of a notification");
        };
        if let NotificationAct::Click(_) = act &&
            let Some(run) = self.runs.get_mut(&run)
        {
            run.may_show_window = Some(Instant::now() + WINDOW_TIME);
        }
        let number = next_number();
        let message = ToServiceWorker::Notification {
            number,
            notification: Box::new(notification),
            act,
        };
        self.begin(run, number, EventKind::Notification, message);
    }

    /// Starts the active worker for something that no page has asked for.
    fn start_alone(
        &mut self,
        world: &mut impl World,
        registration: ServiceWorkerRegistrationId,
    ) -> Option<PipelineId> {
        let registration = self.registrations.get(&registration)?;
        let worker = registration.active?;
        // All pages of the site can be closed by now.
        let mut alone = None;
        if self.run_of(worker).is_none() {
            let partition = &registration.partition;
            let has_page = world.pages().iter().any(|page| {
                page.partition.as_ref() == Some(partition) &&
                    page.event_loop.can_have(&partition.0.origin)
            });
            if !has_page {
                alone = world.start_process(partition, &registration.place, &registration.scope);
            }
        }
        self.start(world, worker, alone.as_ref())
    }

    /// Whether this worker can show a window now. It can do so only once.
    fn take_window(&mut self, run: PipelineId) -> bool {
        let until = self.runs.get_mut(&run).and_then(|run| run.may_show_window.take());
        until.is_some_and(|until| until > Instant::now())
    }

    // Push messages.

    /// The browser has the subscriptions. A scope is enough to name one, as sites in frames of other
    /// sites and private windows cannot have any.
    fn ask_for_push(
        &mut self,
        world: &impl World,
        asker: Asker,
        partition: &Partition,
        registration: ServiceWorkerRegistrationId,
        act: PushAct,
    ) {
        let own = self.own(partition, registration);
        let Some(own) = own.filter(|own| !own.is_unregistered) else {
            return self.answer(asker, Err(invalid_state("The registration is gone")));
        };
        let is_new = matches!(act, PushAct::Subscribe(_));
        if is_new && own.active.is_none() {
            return self.answer(asker, Err(invalid_state("The registration has no active worker")));
        }
        let scope = own.scope.clone();
        let number = next_number();
        self.push_askers.insert(number, asker);
        if !can_have_push(partition) {
            let answer = match act {
                PushAct::Find => PushAnswer::Subscription(None),
                PushAct::Subscribe(_) => PushAnswer::NotAllowed,
                PushAct::Unsubscribe => PushAnswer::Ended(false),
            };
            return self.push_answer(number, answer);
        }
        let callback = GenericCallback::new(move |answer: Result<PushAnswer, _>| {
            tables::tell(ToWorkers::PushAnswer(number, answer.unwrap_or(PushAnswer::Failed)));
        });
        match callback {
            Ok(callback) => world.tell_embedder(EmbedderMsg::Push(scope, act, Some(callback))),
            Err(_) => self.push_answer(number, PushAnswer::Failed),
        }
    }

    fn push_answer(&mut self, number: u64, answer: PushAnswer) {
        let Some(asker) = self.push_askers.remove(&number) else {
            return;
        };
        let answer = match answer {
            PushAnswer::Subscription(subscription) => Ok(ServiceWorkerAnswer::Push(subscription)),
            PushAnswer::Ended(was_there) => Ok(ServiceWorkerAnswer::Done(was_there)),
            PushAnswer::NotAllowed => Err(ServiceWorkerError::NotAllowed(
                "The user has not allowed notifications".to_owned(),
            )),
            PushAnswer::HasOtherKey => {
                Err(invalid_state("There is a subscription with another key already"))
            },
            PushAnswer::Failed => Err(ServiceWorkerError::Abort(
                "The push service cannot be reached".to_owned(),
            )),
        };
        self.answer(asker, answer);
    }

    /// <https://w3c.github.io/push-api/#receiving-push-messages>
    fn push(&mut self, world: &mut impl World, message: PushMessage) {
        if tables::is_loading() {
            return self.early_pushes.push(message);
        }
        let PushMessage { scope, data, done } = message;
        let key = StorageKey {
            origin: scope.origin(),
            tab_site: None,
        };
        let registration = self.find_scope(&(key, false), &scope);
        let Some(registration) = registration.map(|registration| registration.id) else {
            return done(false);
        };
        let Some(run) = self.start_alone(world, registration) else {
            warn!("The service worker for a push message does not start");
            return done(true);
        };
        let number = next_number();
        self.pushes.insert(number, done);
        let message = ToServiceWorker::Push(number, data);
        if !self.begin(run, number, EventKind::Push, message) {
            self.push_is_done(number);
        }
    }

    fn push_is_done(&mut self, number: u64) {
        if let Some(done) = self.pushes.remove(&number) {
            done(true);
        }
    }

    // Requests.

    /// Gives a request to the worker, or drops it, so that it goes to the network.
    fn ask(&mut self, world: &mut impl World, question: Box<FetchQuestion>) {
        let number = question.number;
        if self.try_ask(world, question).is_none() {
            self.preloads.remove(&number);
        }
    }

    fn try_ask(&mut self, world: &mut impl World, question: Box<FetchQuestion>) -> Option<()> {
        let page = world.page(question.client);
        let near = page.as_ref().map(|page| &page.event_loop);
        if question.is_navigation {
            // The last page may have left without a process for the new version.
            self.try_activate(world, question.registration, near);
        }
        let registration = self.registrations.get_mut(&question.registration)?;
        let id = registration.active?;
        let worker = self.workers.get(&id)?;
        if !worker.handles_fetch {
            return None;
        }
        if worker.state == ServiceWorkerState::Activating {
            // The page's thread waits, and the worker may wait for the page.
            if !question.is_synchronous {
                registration.waiting_questions.push(question);
                return Some(());
            }
            return None;
        }
        if question.is_synchronous && self.run_of(id).is_none() {
            return None;
        }
        let run = self.start(world, id, near)?;
        let client = match question.is_navigation {
            true => self.client_id_at(question.client, &question.partition.0.origin),
            false => self.client_id(question.client),
        };
        let (client_id, resulting_client_id) = match question.is_navigation {
            true => (String::new(), client),
            false => (client, String::new()),
        };
        let FetchQuestion {
            number,
            is_navigation,
            is_reload,
            has_preload,
            passed_on,
            request,
            answer,
            ..
        } = *question;
        let info = FetchEventInfo {
            request,
            is_reload,
            client_id,
            resulting_client_id,
            replaces_client_id: String::new(),
            has_preload,
            passed_on,
        };
        let question = Question {
            run,
            is_navigation,
            asked: Instant::now(),
            answer: Some(answer),
            parts: None,
        };
        self.questions.insert(number, question);
        let message = ToServiceWorker::Fetch(number, Box::new(info));
        if !self.begin(run, number, EventKind::Fetch, message) {
            self.end(world, run);
            return None;
        }
        if let Some(preload) = self.preloads.remove(&number) {
            self.send_preload(number, preload);
        }
        Some(())
    }

    fn send_preload(&mut self, number: u64, response: Option<Box<WireResponse>>) {
        if let Some(question) = self.questions.get(&number) &&
            let Some(run) = self.runs.get(&question.run)
        {
            let _ = run.sender.send(ToServiceWorker::Preload(number, response));
        }
    }

    fn fetch_is_answered(&mut self, number: u64, answer: FetchAnswer) {
        let Some(question) = self.questions.get_mut(&number) else {
            return;
        };
        let Some(sender) = question.answer.take() else {
            return;
        };
        let answer = match answer {
            FetchAnswer::NotHandled => HandledFetch::NotHandled,
            FetchAnswer::Failed => HandledFetch::Failed,
            FetchAnswer::Response {
                response,
                is_streamed,
            } => {
                let parts = is_streamed.then(|| {
                    let (sender, receiver) = mpsc::unbounded_channel();
                    question.parts = Some(sender);
                    receiver
                });
                HandledFetch::Response(response, parts)
            },
        };
        let _ = sender.send(answer);
    }

    fn body_part(&mut self, number: u64, part: Result<Option<Vec<u8>>, ()>) {
        let Some(question) = self.questions.get_mut(&number) else {
            return;
        };
        let is_end = !matches!(part, Ok(Some(_)));
        if let Some(parts) = &question.parts {
            let _ = parts.send(part);
        }
        if is_end {
            question.parts = None;
        }
    }

    /// What the rest of the browser has to say.
    pub(crate) fn hear(&mut self, world: &mut impl World, message: ToWorkers) {
        match message {
            ToWorkers::Fetch(question) => self.ask(world, question),
            ToWorkers::Preload(number, response) => {
                if self.questions.contains_key(&number) {
                    self.send_preload(number, response);
                } else if self.registrations.values().any(|registration| {
                    let mut waiting = registration.waiting_questions.iter();
                    waiting.any(|question| question.number == number)
                }) {
                    self.preloads.insert(number, response);
                }
            },
            ToWorkers::Aborted(number) => {
                for registration in self.registrations.values_mut() {
                    registration.waiting_questions.retain(|question| question.number != number);
                }
                self.preloads.remove(&number);
                if let Some(question) = self.questions.remove(&number) &&
                    let Some(run) = self.runs.get(&question.run)
                {
                    let _ = run.sender.send(ToServiceWorker::FetchAborted(number));
                }
            },
            ToWorkers::Navigated(partition, id) => {
                if let Some(registration) = self.own(&partition, id) {
                    let at = Instant::now() + UPDATE_DELAY;
                    registration.update_at.get_or_insert(at);
                }
            },
            ToWorkers::Notification(id, event) => self.notification_event(world, id, event),
            ToWorkers::PushAnswer(number, answer) => self.push_answer(number, answer),
            ToWorkers::Push(message) => self.push(world, message),
            ToWorkers::WindowOpened(number, webview) => {
                let Some(asker) = self.openings.remove(&number) else {
                    return;
                };
                match webview {
                    Some(webview) => {
                        self.navigations.push((asker, BrowsingContextId::from(webview), None));
                        self.pages_have_changed(world);
                    },
                    None => self.answer(asker, Err(type_error("The window could not be opened"))),
                }
            },
            ToWorkers::Script(number, result) => self.script_has_come(world, number, result),
            ToWorkers::Loaded => {
                self.load();
                for message in std::mem::take(&mut self.early_pushes) {
                    self.push(world, message);
                }
            },
            ToWorkers::Forget(sites, is_private, done) => {
                self.forget(world, &sites, is_private);
                if !is_private {
                    self.disk.finish(done);
                }
            },
        }
    }

    fn forget(&mut self, world: &mut impl World, sites: &Sites, is_private: bool) {
        let ids: Vec<_> = (self.registrations.values())
            .filter(|registration| {
                let (key, is_its_private) = &registration.partition;
                *is_its_private == is_private &&
                    (sites.contain(&key.origin.ascii_serialization()) ||
                        is_in_tab_of(key, sites))
            })
            .map(|registration| registration.id)
            .collect();
        for id in ids {
            let registration = &self.registrations[&id];
            let key = (registration.partition.clone(), registration.scope.clone());
            // Before the workers end, or these would go on with their jobs.
            let jobs = self.jobs.remove(&key).unwrap_or_default();
            // What waits for these workers has to fail, not to ask the server.
            for question in self.questions.values_mut() {
                let of = self.runs.get(&question.run).and_then(|run| self.workers.get(&run.worker));
                if of.is_some_and(|worker| worker.registration == id) &&
                    !question.is_navigation &&
                    let Some(answer) = question.answer.take()
                {
                    let _ = answer.send(HandledFetch::Failed);
                }
            }
            self.loads.retain(|_, of| *of != key);
            self.clear(world, id);
            for asker in jobs.into_iter().flat_map(|job| job.askers) {
                let reason = "The data of this site has been deleted".to_owned();
                self.answer(asker, Err(ServiceWorkerError::Abort(reason)));
            }
        }
        // One that has started, but is not part of its registration yet.
        let orphans: Vec<_> = (self.workers.values())
            .filter(|worker| !self.registrations.contains_key(&worker.registration))
            .map(|worker| worker.id)
            .collect();
        for worker in orphans {
            self.make_redundant(world, worker);
        }
    }

    // Pages.

    fn client_id(&mut self, page: PipelineId) -> String {
        let new = || Uuid::new_v4().to_string();
        self.client_ids.entry(page).or_insert_with(|| (new(), None)).0.clone()
    }

    /// The same for a page that is about to load from this origin.
    fn client_id_at(&mut self, page: PipelineId, origin: &ImmutableOrigin) -> String {
        if let Some((_, Some(before))) = self.client_ids.get(&page) &&
            before != origin
        {
            self.client_ids.remove(&page);
        }
        let id = self.client_id(page);
        self.client_ids.insert(page, (id.clone(), Some(origin.clone())));
        id
    }

    fn client_info(&mut self, page: &Page) -> ServiceWorkerClientInfo {
        let id = match &page.partition {
            Some(partition) => self.client_id_at(page.id, &partition.0.origin),
            None => self.client_id(page.id),
        };
        ServiceWorkerClientInfo {
            id,
            url: page.url.clone(),
            frame_type: page.frame_type,
            kind: ServiceWorkerClientType::Window,
            is_visible: page.is_visible,
            is_focused: page.is_focused,
        }
    }

    /// A page with this id that this worker may know of.
    fn client(&self, world: &impl World, partition: &Partition, id: &str) -> Option<Page> {
        let (page, (_, origin)) = self.client_ids.iter().find(|(_, (own, _))| own == id)?;
        let page = world.page(*page)?;
        // On its way to another origin it had this id at the one before.
        let is_there = (origin.as_ref()).is_none_or(|origin| *origin == partition.0.origin);
        (is_there && page.partition.as_ref() == Some(partition) && !page.is_left).then_some(page)
    }

    /// Call this when a page without a server has been made: it has the worker of its creator.
    pub(crate) fn inherit(&self, page: PipelineId, creator: PipelineId) {
        if let Some(controller) = tables::controller(creator) {
            tables::set_controller(page, Some(controller));
        }
    }

    pub(crate) fn page_has_gone(&mut self, world: &mut impl World, page: &Page) {
        let controller = tables::controller(page.id);
        tables::forget(page.id);
        self.connections.remove(&page.id);
        self.kept_messages.remove(&page.id);
        self.client_ids.remove(&page.id);
        self.ready.retain(|(asker, _)| *asker != page.id);
        // It can have been the last one.
        self.runs.values_mut().for_each(|run| run.look_at = None);
        if let Some((_, active)) = controller {
            self.clear_if_unused(world, active.registration);
            self.try_activate(world, active.registration, Some(&page.event_loop));
        }
    }

    /// Call this when pages have been left, or come back.
    pub(crate) fn pages_have_changed(&mut self, world: &mut impl World) {
        if self.is_empty() {
            return;
        }
        if !self.navigations.is_empty() {
            self.navigations.retain(|((worker, _), ..)| self.runs.contains_key(worker));
            let pages = world.pages();
            for (asker, frame, before) in std::mem::take(&mut self.navigations) {
                let mut in_frame = pages.iter().filter(|page| page.frame == frame);
                let Some(page) = in_frame.find(|page| Some(page.id) != before && !page.is_left) else {
                    self.navigations.push((asker, frame, before));
                    continue;
                };
                let partition = self.runs.get(&asker.0).map(|run| run.partition.clone());
                let answer = match page.partition == partition {
                    true => ServiceWorkerAnswer::Client(self.client_info(page)),
                    false => ServiceWorkerAnswer::Nothing,
                };
                self.answer(asker, Ok(answer));
            }
        }
        let waiting: Vec<_> = (self.registrations.values())
            .filter(|registration| registration.waiting.is_some() || registration.is_unregistered)
            .map(|registration| registration.id)
            .collect();
        for id in waiting {
            self.clear_if_unused(world, id);
            self.try_activate(world, id, None);
        }
    }

    pub(crate) fn process_has_ended(
        &mut self,
        world: &mut impl World,
        is_its: impl Fn(&EventLoop) -> bool,
    ) {
        let runs: Vec<_> = (self.runs.iter())
            .filter(|(_, run)| is_its(&run.event_loop))
            .map(|(id, _)| *id)
            .collect();
        for run in runs {
            self.end(world, run);
        }
    }

    pub(crate) fn set_online(&self, is_online: bool) {
        for run in self.runs.values() {
            let _ = run.sender.send(ToServiceWorker::SetOnline(is_online));
        }
    }

    /// The browser ends. Returns once everything is on the disk.
    pub(crate) fn exit(&mut self) {
        for (id, run) in self.runs.drain() {
            tables::forget(id);
            run.event_loop.remove_worker(id);
        }
        self.questions.clear();
        self.disk = Disk::default();
    }

    // What pages and workers ask.

    /// The gateway has checked that the process may speak for this origin.
    pub(crate) fn hear_script(
        &mut self,
        world: &mut impl World,
        from: PipelineId,
        origin: ImmutableOrigin,
        message: ServiceWorkerMessage,
    ) {
        if let Some(run) = self.runs.get_mut(&from) {
            run.heard = Instant::now();
            let partition = run.partition.clone();
            return match message {
                ServiceWorkerMessage::FromWorker(message) => {
                    self.hear_worker(world, from, &partition, message)
                },
                ServiceWorkerMessage::Connect(..) | ServiceWorkerMessage::WaitUntilReady(_) => {},
                message => self.hear_client(world, from, &partition, None, message),
            };
        }
        let page = world.page(from);
        let partition = (page.as_ref())
            .and_then(|page| page.partition.clone())
            .filter(|partition| partition.0.origin == origin);
        match (message, page) {
            (ServiceWorkerMessage::Connect(callback, answer), page) => {
                let (Some(partition), Some(page)) = (partition, page) else {
                    let _ = answer.send(None);
                    return;
                };
                let _ = answer.send(self.controller_info(page.id));
                self.connections.insert(from, (partition, callback));
                for event in self.kept_messages.remove(&from).unwrap_or_default() {
                    self.tell(from, event);
                }
            },
            (ServiceWorkerMessage::FromWorker(_), _) => {},
            (message, Some(page)) if let Some(partition) = &partition => {
                self.hear_client(world, from, partition, Some(page), message)
            },
            (message, _) => warn!("A page without service workers has sent {message:?}"),
        }
    }

    fn hear_client(
        &mut self,
        world: &mut impl World,
        from: PipelineId,
        partition: &Partition,
        page: Option<Page>,
        message: ServiceWorkerMessage,
    ) {
        use ServiceWorkerMessage as Message;
        match message {
            Message::Register {
                number,
                script_url,
                mut scope,
                kind,
                update_via_cache,
            } => {
                let Some(page) = page else {
                    return;
                };
                scope.set_fragment(None);
                let mut script_url = script_url;
                script_url.set_fragment(None);
                if let Err(error) = check_addresses(&partition.0.origin, &script_url, &scope) {
                    return self.answer((from, number), Err(error));
                }
                let job = Job {
                    kind: JobKind::Register {
                        script_url,
                        kind,
                        update_via_cache,
                        referrer: Some(page.url).filter(|url| url.origin() == partition.0.origin),
                    },
                    place: page.place,
                    askers: vec![(from, number)],
                    is_answered: false,
                    stage: Stage::Queued,
                };
                self.add_job(world, (partition.clone(), scope), job);
            },
            Message::WaitUntilReady(number) => {
                self.ready.push((from, number));
                self.look_who_is_ready(world);
            },
            Message::Find(number, url) => {
                let found = self.find_for(partition, &url).map(|registration| registration.id);
                // One that has no worker yet is not there for scripts.
                let info = found.and_then(|id| self.info(id)).filter(has_worker);
                let answer = info.map_or(ServiceWorkerAnswer::Nothing, |info| {
                    ServiceWorkerAnswer::Registration(info)
                });
                self.answer((from, number), Ok(answer));
            },
            Message::List(number) => {
                let own = self.registrations.values().filter(|registration| {
                    registration.partition == *partition && !registration.is_unregistered
                });
                let mut all: Vec<_> = own
                    .filter_map(|registration| self.info(registration.id))
                    .filter(has_worker)
                    .collect();
                all.sort_by_key(|info| info.id);
                self.answer((from, number), Ok(ServiceWorkerAnswer::Registrations(all)));
            },
            Message::Update(number, id) => {
                let registration = self.own(partition, id);
                let Some(registration) = registration.filter(|own| !own.is_unregistered) else {
                    let error = type_error("The registration is gone");
                    return self.answer((from, number), Err(error));
                };
                if registration.newest().is_none() {
                    let error = invalid_state("The registration has no worker");
                    return self.answer((from, number), Err(error));
                }
                let scope = registration.scope.clone();
                let is_installing = self.runs.get(&from).is_some_and(|run| {
                    (self.workers.get(&run.worker)).is_some_and(|worker| {
                        matches!(
                            worker.state,
                            ServiceWorkerState::Parsed | ServiceWorkerState::Installing
                        )
                    })
                });
                if is_installing {
                    let error = invalid_state("The worker is being installed");
                    return self.answer((from, number), Err(error));
                }
                self.add_update(world, (partition.clone(), scope), vec![(from, number)]);
            },
            Message::Unregister(number, id) => {
                let registration = self.own(partition, id);
                let Some(registration) = registration.filter(|own| !own.is_unregistered) else {
                    let answer = Ok(ServiceWorkerAnswer::Done(false));
                    return self.answer((from, number), answer);
                };
                let key = (partition.clone(), registration.scope.clone());
                let job = Job {
                    kind: JobKind::Unregister,
                    place: registration.place.clone(),
                    askers: vec![(from, number)],
                    is_answered: false,
                    stage: Stage::Queued,
                };
                self.add_job(world, key, job);
            },
            Message::PostToWorker(id, data) => {
                let is_own = (self.workers.get(&id))
                    .and_then(|worker| self.registrations.get(&worker.registration))
                    .is_some_and(|registration| registration.partition == *partition);
                if !is_own {
                    return;
                }
                let source = match &page {
                    Some(page) => ServiceWorkerMessageSource::Client(self.client_info(page)),
                    None => {
                        let worker = self.runs.get(&from).map(|run| run.worker);
                        match worker.and_then(|worker| self.workers.get(&worker)) {
                            Some(worker) => ServiceWorkerMessageSource::Worker(worker.info()),
                            None => return,
                        }
                    },
                };
                let near = page.as_ref().map(|page| &page.event_loop);
                let Some(run) = self.start(world, id, near) else {
                    return;
                };
                if let Some(run) = self.runs.get(&run) {
                    world.give_ports(&data, run.event_loop.id());
                }
                let number = next_number();
                let message = ToServiceWorker::Message {
                    number,
                    source,
                    origin: partition.0.origin.clone(),
                    data,
                };
                self.begin(run, number, EventKind::Message, message);
            },
            Message::SetPreload {
                number,
                registration,
                is_enabled,
                header,
            } => {
                let own = self.own(partition, registration);
                let Some(own) = own.filter(|own| own.active.is_some()) else {
                    let error = invalid_state("The registration has no active worker");
                    return self.answer((from, number), Err(error));
                };
                if let Some(is_enabled) = is_enabled {
                    own.has_preload = is_enabled;
                }
                if let Some(header) = header {
                    own.preload_header = header;
                }
                self.note_active(partition);
                self.save(registration);
                self.answer((from, number), Ok(ServiceWorkerAnswer::Done(true)));
            },
            Message::ShowNotification {
                number,
                registration,
                notification,
                icon,
                image,
            } => {
                let asker = (from, number);
                let pictures = [icon, image];
                if let Err(error) = self.show_notification(
                    world,
                    asker,
                    partition,
                    registration,
                    *notification,
                    pictures,
                ) {
                    self.answer(asker, Err(error));
                }
            },
            // <https://notifications.spec.whatwg.org/#dom-serviceworkerregistration-getnotifications>
            Message::GetNotifications(number, registration, tag) => {
                let is_own = self.own(partition, registration).is_some();
                let own = self.notices.iter().filter(|notice| {
                    is_own &&
                        notice.registration == registration &&
                        notice.asker.is_none() &&
                        (tag.is_empty() || notice.notification.info.tag == tag)
                });
                let own = own.map(|notice| notice.notification.clone()).collect();
                self.answer((from, number), Ok(ServiceWorkerAnswer::Notifications(own)));
            },
            Message::CloseNotification(id) => {
                let of = self.notices.iter().find(|notice| notice.notification.info.id == id);
                let of = of.map(|notice| notice.registration);
                if of.is_some_and(|of| self.own(partition, of).is_some()) {
                    self.notices.retain(|notice| notice.notification.info.id != id);
                    world.tell_embedder(EmbedderMsg::CloseNotification(None, id));
                }
            },
            Message::Push(number, registration, act) => {
                self.ask_for_push(world, (from, number), partition, registration, act);
            },
            Message::GetPreload(number, registration) => {
                let answer = match self.own(partition, registration) {
                    Some(own) => Ok(ServiceWorkerAnswer::Preload {
                        is_enabled: own.has_preload,
                        header: own.preload_header.clone(),
                    }),
                    None => Err(invalid_state("The registration is gone")),
                };
                self.answer((from, number), answer);
            },
            Message::Connect(..) | Message::FromWorker(_) => {},
        }
    }

    fn add_update(&mut self, world: &mut impl World, key: JobKey, askers: Vec<Asker>) {
        let Some(registration) = self.find_scope(&key.0, &key.1) else {
            return;
        };
        let job = Job {
            kind: JobKind::Update,
            place: registration.place.clone(),
            askers,
            is_answered: false,
            stage: Stage::Queued,
        };
        self.add_job(world, key, job);
    }

    fn hear_worker(
        &mut self,
        world: &mut impl World,
        from: PipelineId,
        partition: &Partition,
        message: FromServiceWorker,
    ) {
        let Some(run) = self.runs.get_mut(&from) else {
            return;
        };
        let worker = run.worker;
        match message {
            FromServiceWorker::Started {
                is_fine,
                handles_fetch,
            } => {
                if std::mem::replace(&mut run.has_started, true) {
                    return;
                }
                run.worked = Instant::now();
                // What it was started for begins only now.
                if run.may_show_window.is_some() {
                    run.may_show_window = Some(Instant::now() + WINDOW_TIME);
                }
                self.has_started(world, worker, is_fine, handles_fetch);
                if !is_fine {
                    self.end(world, from);
                }
            },
            FromServiceWorker::EventDone(number, is_fine) => {
                if run.ping.is_some_and(|(ping, _)| ping == number) {
                    run.ping = None;
                    return;
                }
                let Some((kind, _)) = run.events.remove(&number) else {
                    return;
                };
                run.worked = Instant::now();
                run.look_at = None;
                if kind == EventKind::Fetch {
                    self.questions.remove(&number);
                }
                self.push_is_done(number);
                self.event_is_done(world, worker, kind, is_fine);
                if let Some(registration) = self.workers.get(&worker).map(|own| own.registration) {
                    self.clear_if_unused(world, registration);
                }
            },
            FromServiceWorker::FetchAnswer(number, answer) => {
                if run.events.contains_key(&number) {
                    self.fetch_is_answered(number, *answer);
                }
            },
            FromServiceWorker::BodyPart(number, part) => {
                if run.events.contains_key(&number) {
                    self.body_part(number, Ok(Some(part.into_vec())));
                }
            },
            FromServiceWorker::BodyEnd(number, is_fine) => {
                if run.events.contains_key(&number) {
                    self.body_part(number, if is_fine { Ok(None) } else { Err(()) });
                }
            },
            FromServiceWorker::SkipWaiting(number) => {
                let Some(worker) = self.workers.get_mut(&worker) else {
                    return;
                };
                worker.skips_waiting = true;
                let registration = worker.registration;
                self.try_activate(world, registration, None);
                self.answer((from, number), Ok(ServiceWorkerAnswer::Done(true)));
            },
            FromServiceWorker::Claim(number) => {
                let answer = self.claim(world, from, partition);
                self.answer((from, number), answer);
            },
            FromServiceWorker::GetClient(number, id) => {
                let answer = match self.client(world, partition, &id) {
                    Some(page) => ServiceWorkerAnswer::Client(self.client_info(&page)),
                    None => ServiceWorkerAnswer::Nothing,
                };
                self.answer((from, number), Ok(answer));
            },
            FromServiceWorker::MatchClients {
                number,
                include_uncontrolled,
                kind,
            } => {
                let mut pages = world.pages();
                pages.retain(|page| {
                    page.partition.as_ref() == Some(partition) &&
                        !page.is_left &&
                        (include_uncontrolled ||
                            tables::controller(page.id)
                                .is_some_and(|(_, active)| active.worker == worker))
                });
                if !matches!(kind, ServiceWorkerClientType::Window | ServiceWorkerClientType::All) {
                    pages.clear();
                }
                // The one that the user has, then the oldest.
                pages.sort_by_key(|page| (!page.is_focused, page.id));
                let clients = pages.iter().map(|page| self.client_info(page)).collect();
                self.answer((from, number), Ok(ServiceWorkerAnswer::Clients(clients)));
            },
            FromServiceWorker::PostToClient(id, data) => {
                let Some(page) = self.client(world, partition, &id) else {
                    return;
                };
                let Some(source) = self.workers.get(&worker).map(Worker::info) else {
                    return;
                };
                world.give_ports(&data, page.event_loop.id());
                let event = ServiceWorkerEvent::Message {
                    source,
                    origin: partition.0.origin.clone(),
                    data,
                };
                if self.connections.contains_key(&page.id) {
                    self.tell(page.id, event);
                } else {
                    let kept = self.kept_messages.entry(page.id).or_default();
                    if kept.len() < MOST_KEPT_MESSAGES {
                        kept.push(event);
                    }
                }
            },
            FromServiceWorker::Focus(number, id) => {
                let answer = match self.client(world, partition, &id) {
                    // A site must not get in front of what the user does.
                    Some(_) if !self.take_window(from) => {
                        let reason = "The user has not clicked on a notification".to_owned();
                        Err(ServiceWorkerError::InvalidAccess(reason))
                    },
                    Some(page) => {
                        world.focus(page.id);
                        let info = self.client_info(&page);
                        Ok(ServiceWorkerAnswer::Client(ServiceWorkerClientInfo {
                            is_visible: true,
                            is_focused: true,
                            ..info
                        }))
                    },
                    None => Err(type_error("The page is gone")),
                };
                self.answer((from, number), answer);
            },
            FromServiceWorker::OpenWindow(number, url) => {
                let asker = (from, number);
                if !self.take_window(from) {
                    let reason = "The user has not clicked on a notification".to_owned();
                    return self.answer(asker, Err(ServiceWorkerError::InvalidAccess(reason)));
                }
                let own = next_number();
                let answer = GenericCallback::new(move |webview| {
                    tables::tell(ToWorkers::WindowOpened(own, webview.ok().flatten()));
                });
                let Ok(answer) = answer.map_err(drop) else {
                    return;
                };
                if !matches!(url.scheme(), "http" | "https") {
                    return self.answer(asker, Err(type_error("This address cannot be opened")));
                }
                self.openings.insert(own, asker);
                let origin = partition.0.origin.clone();
                world.tell_embedder(EmbedderMsg::OpenWindowForWorker(url, origin, answer));
            },
            FromServiceWorker::Navigate(number, id, url) => {
                let page = self.client(world, partition, &id).filter(|page| {
                    tables::controller(page.id).is_some_and(|(_, active)| active.worker == worker)
                });
                let answer = match page {
                    Some(page) if matches!(url.scheme(), "http" | "https") => {
                        let mut there = page.url.clone();
                        there.set_fragment(url.fragment());
                        let stays = url.fragment().is_some() && there == url;
                        world.navigate(page.id, &partition.0.origin, url);
                        if !stays {
                            // The next page of the frame answers it.
                            return self.navigations.push(((from, number), page.frame, Some(page.id)));
                        }
                        Ok(ServiceWorkerAnswer::Client(self.client_info(&page)))
                    },
                    _ => Err(type_error("The worker cannot do this with this page")),
                };
                self.answer((from, number), answer);
            },
            FromServiceWorker::Ended => self.end(world, from),
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-claim>
    fn claim(&mut self, world: &impl World, from: PipelineId, partition: &Partition) -> Answer {
        let worker = self.runs.get(&from).map(|run| run.worker);
        let registration = self.registration_of(from);
        let active = registration
            .filter(|registration| registration.active == worker && !registration.is_unregistered)
            .and_then(|registration| self.active(registration));
        let Some(active) = active else {
            return Err(invalid_state("The worker is not active"));
        };
        for page in world.pages() {
            let is_new = page.partition.as_ref() == Some(partition) &&
                !tables::is_barred(page.id) &&
                (self.find_for(partition, &page.url))
                    .is_some_and(|registration| registration.id == active.registration) &&
                tables::controller(page.id).is_none_or(|(_, own)| own.worker != active.worker);
            if is_new {
                tables::set_controller(page.id, Some((partition.clone(), active.clone())));
                self.tell_of_controller(page.id);
            }
        }
        Ok(ServiceWorkerAnswer::Done(true))
    }

    // Time.

    fn idle_time(&self, world: &impl World, partition: &Partition) -> Duration {
        let pages = world.pages();
        let has_pages = pages.iter().any(|page| page.partition.as_ref() == Some(partition));
        let time = if has_pages { IDLE } else { IDLE_ALONE };
        self.idle.unwrap_or(time)
    }

    /// When [`Self::look_at_time`] has to be called.
    pub(crate) fn next_time(&self) -> Option<Instant> {
        let updates = self.registrations.values().filter_map(|registration| registration.update_at);
        let runs = self.runs.values().map(|run| {
            if let Some(stopped) = run.stopped {
                return stopped + MOST_END;
            }
            if !run.has_started {
                return run.started + MOST_START;
            }
            if run.events.is_empty() {
                return (run.look_at).unwrap_or(run.worked + self.idle.unwrap_or(IDLE_ALONE));
            }
            match run.ping {
                Some((_, asked)) => asked + MOST_SILENCE,
                None => run.heard.max(run.worked) + PING,
            }
        });
        let questions = (self.questions.values())
            .filter(|question| question.is_navigation && question.answer.is_some())
            .map(|question| question.asked + MOST_NAVIGATION);
        updates.chain(runs).chain(questions).min()
    }

    /// Sees to everything whose time has come.
    pub(crate) fn look_at_time(&mut self, world: &mut impl World) {
        let now = Instant::now();
        if self.next_time().is_none_or(|time| time > now) {
            return;
        }
        let mut updates = vec![];
        for registration in self.registrations.values_mut() {
            if registration.update_at.is_some_and(|at| at <= now) {
                registration.update_at = None;
                if !registration.is_unregistered {
                    updates.push((registration.partition.clone(), registration.scope.clone()));
                }
            }
        }
        for key in updates {
            self.add_update(world, key, vec![]);
        }
        for question in self.questions.values_mut() {
            // The worker can go on, but nobody waits for it.
            if question.is_navigation && question.asked + MOST_NAVIGATION <= now {
                question.answer = None;
            }
        }
        for id in self.runs.keys().copied().collect::<Vec<_>>() {
            let Some(run) = self.runs.get(&id) else {
                continue;
            };
            let has_long_event =
                (run.events.values()).any(|(_, begun)| *begun + MOST_EVENT <= now);
            if let Some(stopped) = run.stopped {
                if stopped + MOST_END <= now {
                    self.end(world, id);
                }
            } else if !run.has_started {
                if run.started + MOST_START <= now {
                    self.end_bad(world, id);
                }
            } else if run.events.is_empty() {
                let idle = self.idle_time(world, &run.partition);
                let run = self.runs.get_mut(&id).expect("it was there");
                if run.worked + idle <= now {
                    run.stopped = Some(now);
                    let _ = run.sender.send(ToServiceWorker::Stop);
                } else {
                    run.look_at = Some(run.worked + idle);
                }
            } else if has_long_event {
                self.end(world, id);
            } else if let Some((_, asked)) = run.ping {
                if asked + MOST_SILENCE <= now {
                    warn!("A service worker does not listen any longer");
                    self.end_bad(world, id);
                }
            } else if run.heard.max(run.worked) + PING <= now {
                let run = self.runs.get_mut(&id).expect("it was there");
                let number = next_number();
                run.ping = Some((number, now));
                let _ = run.sender.send(ToServiceWorker::Ping(number));
            }
        }
    }
}

fn registration_partition(
    all: &HashMap<ServiceWorkerRegistrationId, Registration>,
    id: ServiceWorkerRegistrationId,
) -> Partition {
    all[&id].partition.clone()
}

fn has_worker(info: &ServiceWorkerRegistrationInfo) -> bool {
    info.installing.is_some() || info.waiting.is_some() || info.active.is_some()
}

/// Whether two jobs one after the other are the same, so that one is enough.
fn is_same_job(first: &JobKind, second: &JobKind) -> bool {
    match (first, second) {
        (
            JobKind::Register {
                script_url,
                kind,
                update_via_cache,
                ..
            },
            JobKind::Register {
                script_url: other_url,
                kind: other_kind,
                update_via_cache: other_cache,
                ..
            },
        ) => (script_url, kind, update_via_cache) == (other_url, other_kind, other_cache),
        _ => first == second,
    }
}

/// Whether these are of a frame in a tab of one of the sites.
fn is_in_tab_of(key: &StorageKey, sites: &Sites) -> bool {
    match (sites, &key.tab_site) {
        (Sites::Named(names), Some(tab)) => {
            site_of(tab).is_some_and(|site| names.contains(&site))
        },
        _ => false,
    }
}
