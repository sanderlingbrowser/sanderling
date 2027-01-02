//! Newer versions of extensions: where to ask for them, how to know that they are from the same
//! maker, and when to put them in place of the old ones. And packages from the Chrome Web Store,
//! which come from the same server.
//!
//! Only extensions that are signed are updated, and only with a package that is signed for the same
//! id. One from the store needs the store's own signature too, so that a stolen key of a maker is
//! not enough. A version that wants more than the old one waits for the user to say yes.
//!
//! The store's answers also say which extensions Google has found to be malware. Those are switched
//! off. Asking for updates is all it takes, so nothing more is sent for that.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{self, AtomicBool};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::json;
use servo::EventLoopWaker;
use url::Url;

use super::library::{
    Candidate, InstallQuestion, Library, Opener, Place, Record, is_id, short_name,
};
use super::package::{LARGEST_FILE, Package};
use super::{Extension, Extensions, permissions};
use crate::whole_file;

/// Where the Chrome Web Store has its packages. It writes this into every manifest.
const STORE: &str = "https://clients2.google.com/service/update2/crx";
/// The version of Chrome that extensions see, see `api.js`.
const CHROME: &str = "159.0.0.0";
/// As often as Chrome.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 3600);
/// So that pages come first when the browser starts.
const START_DELAY: Duration = Duration::from_secs(60);
/// The clock does not go on while the computer sleeps.
const TICK: Duration = Duration::from_secs(10 * 60);
/// Its time says when the last look was.
const CHECKED: &str = "updates-checked";
const LARGEST_ANSWER: usize = 1 << 20;
/// Of an address, as in Chrome.
const LONGEST_ADDRESS: usize = 2000;

/// Fetches a file that has at most so many bytes. None if it cannot be had.
pub type Get = Box<dyn Fn(&Url, usize) -> Option<Vec<u8>> + Send>;

/// A newer version that is in place, but not in use yet.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Next {
    /// The name of the folder in `programs`.
    pub folder: String,
    pub version: String,
    pub is_from_store: bool,
}

/// What the store says against an extension, as Chrome reads it from the same answers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// Nobody can switch it on.
    Malware,
    /// These two are switched off once, and the user can switch them on again.
    Unwanted,
    AgainstRules,
}

impl Mark {
    /// For the user.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Malware => "The Chrome Web Store has marked it as malware, so it stays off.",
            Self::Unwanted => "The Chrome Web Store has marked it as possibly unwanted software.",
            Self::AgainstRules => "The Chrome Web Store says that it breaks the store's rules.",
        }
    }
}

/// An extension that was switched off because of its mark.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Block {
    pub mark: Mark,
    pub was_on: bool,
}

/// An extension that may have a newer version.
struct Wanted {
    id: String,
    version: String,
    source: Url,
    /// See [`Record::declined`].
    declined: Option<String>,
    mark: Option<Mark>,
}

/// A newer version that has been fetched.
pub struct Update(Candidate);

/// What became of one.
pub enum Staged {
    /// It is used as soon as the extension has nothing to do.
    Waits,
    /// The user has to say yes, see [`Extensions::accept_update`].
    Asks(InstallQuestion, Update),
}

/// Looks for newer versions on a thread of its own.
pub struct Updater {
    shared: Arc<Shared>,
    answers: Sender<Vec<Wanted>>,
    /// The number of changes that `known` is from.
    seen: Cell<Option<u64>>,
    known: RefCell<BTreeSet<String>>,
}

struct Shared {
    is_on: AtomicBool,
    /// Whether the thread waits for the list of extensions.
    needs_list: AtomicBool,
    asked: Mutex<Asked>,
    has_asked: Condvar,
    updates: Mutex<Vec<Update>>,
    /// The id of each extension whose mark has changed.
    marks: Mutex<Vec<(String, Option<Mark>)>>,
    status: Mutex<Status>,
    has_news: AtomicBool,
}

/// Why to look before it is time.
#[derive(Default)]
struct Asked {
    by_user: bool,
    /// There is an extension that has not been looked for yet.
    has_new: bool,
}

#[derive(Clone, Copy, Default)]
enum Status {
    #[default]
    Waiting,
    Looking,
    /// How many extensions could not be looked for.
    Done(usize),
}

struct Work {
    shared: Arc<Shared>,
    lists: Receiver<Vec<Wanted>>,
    opener: Opener,
    get: Get,
    waker: Box<dyn EventLoopWaker>,
    /// See [`CHECKED`].
    checked: PathBuf,
}

impl Updater {
    pub fn start(
        extensions: &Extensions,
        is_on: bool,
        get: Get,
        waker: Box<dyn EventLoopWaker>,
    ) -> Self {
        let shared = Arc::new(Shared {
            is_on: AtomicBool::new(is_on),
            needs_list: AtomicBool::new(false),
            asked: Mutex::default(),
            has_asked: Condvar::new(),
            updates: Mutex::default(),
            marks: Mutex::default(),
            status: Mutex::default(),
            has_news: AtomicBool::new(false),
        });
        let (answers, lists) = channel();
        let work = Work {
            shared: shared.clone(),
            lists,
            opener: extensions.opener(),
            get,
            waker,
            checked: extensions.storage_folder.join(CHECKED),
        };
        // Without the thread the extensions stay as they are.
        let _ = thread::Builder::new()
            .name("Extension updates".into())
            .spawn(move || work.run());
        Self {
            shared,
            answers,
            seen: Cell::default(),
            known: RefCell::default(),
        }
    }

    pub fn is_on(&self) -> bool {
        self.shared.is_on.load(atomic::Ordering::Relaxed)
    }

    pub fn turn(&self, is_on: bool) {
        self.shared.is_on.store(is_on, atomic::Ordering::Relaxed);
    }

    /// Looks right away, also for versions that the user did not want before.
    pub fn check(&self) {
        lock(&self.shared.asked).by_user = true;
        self.shared.has_asked.notify_one();
    }

    /// Tells the thread what there is, if it wants to know. Call this in every turn.
    pub fn help(&self, extensions: &Extensions) {
        let changes = extensions.changes();
        if self
            .seen
            .replace(Some(changes))
            .is_none_or(|seen| seen != changes)
        {
            let ids = extensions.signed_ids();
            let mut known = self.known.borrow_mut();
            // The first list is from the last time.
            if changes > 0 && !ids.is_subset(&known) {
                lock(&self.shared.asked).has_new = true;
                self.shared.has_asked.notify_one();
            }
            *known = ids;
        }
        if self.shared.needs_list.swap(false, atomic::Ordering::AcqRel) {
            // The thread cannot be gone.
            let _ = self.answers.send(extensions.wanted_updates());
        }
    }

    /// Whether [`Updater::describe`] has changed.
    pub fn take_news(&self) -> bool {
        self.shared.has_news.swap(false, atomic::Ordering::AcqRel)
    }

    /// The id of an extension that the store has marked, or not any more, for
    /// [`Extensions::set_mark`].
    pub fn take_mark(&self) -> Option<(String, Option<Mark>)> {
        lock(&self.shared.marks).pop()
    }

    pub fn take_update(&self) -> Option<Update> {
        lock(&self.shared.updates).pop()
    }

    /// For the user.
    pub fn describe(&self) -> String {
        match *lock(&self.shared.status) {
            Status::Waiting => "Sanderling looks for new versions every few hours.".into(),
            Status::Looking => "Looking for newer versions…".into(),
            Status::Done(0) => "The last look went well.".into(),
            Status::Done(1) => "One extension could not be checked.".into(),
            Status::Done(count) => format!("{count} extensions could not be checked."),
        }
    }
}

impl Work {
    fn run(self) {
        let mut wait = START_DELAY;
        loop {
            let Asked { by_user, has_new } = self.wait(wait);
            wait = TICK;
            let is_on = self.shared.is_on.load(atomic::Ordering::Relaxed);
            if !by_user && !(is_on && (has_new || self.is_due())) {
                continue;
            }
            self.shared
                .needs_list
                .store(true, atomic::Ordering::Release);
            self.waker.wake();
            // The browser has ended if there is none.
            let Ok(list) = self.lists.recv() else { return };
            self.set(Status::Looking);
            let mut failures = 0;
            look(&list, by_user, &self.opener, &self.get, |result| {
                match result {
                    Ok(News::Mark(id, mark)) => lock(&self.shared.marks).push((id, mark)),
                    Ok(News::Update(update)) => lock(&self.shared.updates).push(update),
                    Err(error) => {
                        eprintln!("sanderling: updates of extensions: {error}");
                        failures += 1;
                    }
                }
                self.waker.wake();
            });
            // Also after failures: a server that is gone is not asked all the time.
            if let Err(error) = whole_file::write(&self.checked, b"") {
                eprintln!("sanderling: updates of extensions: {error}");
            }
            self.set(Status::Done(failures));
        }
    }

    /// The clock can be set back too, which counts as long ago.
    fn is_due(&self) -> bool {
        let checked = fs::metadata(&self.checked).and_then(|file| file.modified());
        let is_recent = |time: SystemTime| time.elapsed().is_ok_and(|time| time < CHECK_EVERY);
        !checked.is_ok_and(is_recent)
    }

    fn wait(&self, time: Duration) -> Asked {
        let asked = lock(&self.shared.asked);
        let is_quiet = |asked: &mut Asked| !asked.by_user && !asked.has_new;
        let waited = (self.shared.has_asked).wait_timeout_while(asked, time, is_quiet);
        let (mut asked, _) = waited.unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *asked)
    }

    fn set(&self, status: Status) {
        *lock(&self.shared.status) = status;
        self.shared.has_news.store(true, atomic::Ordering::Release);
        self.waker.wake();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

enum News {
    Update(Update),
    /// Of the extension with this id. None if the store has nothing against it any more.
    Mark(String, Option<Mark>),
}

/// Asks all servers, and fetches what is new. `found` gets each update, and an error for each
/// extension that has none because something went wrong.
fn look(
    list: &[Wanted],
    is_asked: bool,
    opener: &Opener,
    get: &Get,
    mut found: impl FnMut(Result<News, String>),
) {
    let mut servers: BTreeMap<&Url, Vec<&Wanted>> = BTreeMap::new();
    for wanted in list {
        servers.entry(&wanted.source).or_default().push(wanted);
    }
    for (server, list) in servers {
        for (address, list) in questions(server, &list) {
            let answer = get(&address, LARGEST_ANSWER).ok_or("it does not answer".to_owned());
            let offers = answer.and_then(|answer| read_offers(&answer));
            let offers = match offers {
                Ok(offers) => offers,
                Err(error) => {
                    let host = server.host_str().unwrap_or_default();
                    for wanted in list {
                        found(Err(format!("{}: {host}: {error}", wanted.id)));
                    }
                    continue;
                }
            };
            for wanted in list {
                let Some(app) = offers.get(&wanted.id) else {
                    continue;
                };
                // A maker's own server has no say in this.
                let mark = app.mark.filter(|_| wanted.source.as_str() == STORE);
                if mark != wanted.mark {
                    found(Ok(News::Mark(wanted.id.clone(), mark)));
                }
                if mark == Some(Mark::Malware) {
                    continue;
                }
                let offer = app.offer.as_ref();
                let offer = offer.filter(|offer| {
                    let is_declined = wanted.declined.as_ref() == Some(&offer.version);
                    is_newer(&offer.version, &wanted.version)
                        && offer.is_for_this_browser
                        && (is_asked || !is_declined)
                });
                if let Some(offer) = offer {
                    let update = fetch(wanted, offer, opener, get);
                    found(
                        update
                            .map(News::Update)
                            .map_err(|error| format!("{}: {error}", wanted.id)),
                    );
                }
            }
        }
    }
}

/// The addresses that ask about these extensions, each with those that it asks about.
fn questions<'a>(server: &Url, list: &[&'a Wanted]) -> Vec<(Url, Vec<&'a Wanted>)> {
    let mut start = server.clone();
    if server.as_str() == STORE {
        start
            .query_pairs_mut()
            .append_pair("response", "updatecheck")
            .append_pair("acceptformat", "crx3")
            .append_pair("prodversion", CHROME);
    }
    let mut questions: Vec<(Url, Vec<&Wanted>)> = Vec::new();
    for wanted in list {
        let about = format!("id={}&v={}&uc", wanted.id, wanted.version);
        let with = |address: &Url| {
            let mut address = address.clone();
            address.query_pairs_mut().append_pair("x", &about);
            address
        };
        if let Some((address, asked)) = questions.last_mut() {
            let longer = with(address);
            if longer.as_str().len() <= LONGEST_ADDRESS {
                *address = longer;
                asked.push(wanted);
                continue;
            }
        }
        questions.push((with(&start), vec![wanted]));
    }
    questions
}

struct App {
    /// None if there is nothing new.
    offer: Option<Offer>,
    mark: Option<Mark>,
}

struct Offer {
    version: String,
    /// The address of the package.
    package: String,
    is_for_this_browser: bool,
}

/// What a server has, by the id of the extension.
fn read_offers(answer: &[u8]) -> Result<BTreeMap<String, App>, String> {
    let text = std::str::from_utf8(answer).map_err(|_| "the answer is not text")?;
    let document = roxmltree::Document::parse(text).map_err(|error| error.to_string())?;
    let root = document.root_element();
    if root.tag_name().name() != "gupdate" {
        return Err("the answer is not about updates".into());
    }
    let apps = root.children().filter(|node| node.is_named("app"));
    let offers = apps.filter_map(|app| {
        let check = app.children().find(|node| node.is_named("updatecheck"))?;
        // Without these two there is nothing new.
        let new = check.attribute("version").zip(check.attribute("codebase"));
        let offer = new.map(|(version, package)| {
            let least = check.attribute("prodversionmin");
            Offer {
                version: version.to_owned(),
                package: package.to_owned(),
                is_for_this_browser: least.is_none_or(|least| !is_newer(least, CHROME)),
            }
        });
        let has = |name| check.attribute(name) == Some("true");
        let mark = if has("_malware") {
            Some(Mark::Malware)
        } else if has("_potentially_uws") {
            Some(Mark::Unwanted)
        } else {
            has("_policy_violation").then_some(Mark::AgainstRules)
        };
        Some((app.attribute("appid")?.to_owned(), App { offer, mark }))
    });
    Ok(offers.collect())
}

trait Named {
    fn is_named(&self, name: &str) -> bool;
}

impl Named for roxmltree::Node<'_, '_> {
    /// In whatever namespace. Makers write these files by hand.
    fn is_named(&self, name: &str) -> bool {
        self.is_element() && self.tag_name().name() == name
    }
}

fn fetch(wanted: &Wanted, offer: &Offer, opener: &Opener, get: &Get) -> Result<Update, String> {
    let address = Url::parse(&offer.package).map_err(|error| error.to_string())?;
    if address.scheme() != "https" {
        return Err("the new version cannot be fetched safely".into());
    }
    let package = get(&address, LARGEST_FILE as usize).ok_or("the new version did not arrive")?;
    let is_store = wanted.source.as_str() == STORE;
    let candidate = open(package, &wanted.id, is_store, opener)?;
    let extension = candidate.extension.as_ref();
    if extension.is_none_or(|extension| extension.version != offer.version) {
        return Err("the new version is not the one that was offered".into());
    }
    Ok(Update(candidate))
}

/// Unpacks a package that must be signed for this id.
fn open(bytes: Vec<u8>, id: &str, is_store: bool, opener: &Opener) -> Result<Candidate, String> {
    let package = Package::from_bytes(bytes)?;
    if package.signed_id.as_deref() != Some(id) {
        return Err("The package is not signed by the extension's own maker.".into());
    }
    if is_store && !package.is_from_store {
        return Err("The package is not signed by the Chrome Web Store.".into());
    }
    opener.unpack(package)
}

/// The extension that a page of the Chrome Web Store is about.
pub fn store_id(page: &Url) -> Option<String> {
    let start: &[&str] = match page.host_str()? {
        "chromewebstore.google.com" => &["detail"],
        "chrome.google.com" => &["webstore", "detail"],
        _ => return None,
    };
    let path: Vec<_> = page.path_segments()?.filter(|it| !it.is_empty()).collect();
    // The name comes between, but it can be left out.
    let rest = path.strip_prefix(start)?;
    let id = rest.iter().take(2).find(|part| is_id(part))?;
    (page.scheme() == "https").then(|| (*id).to_owned())
}

/// Fetches an extension from the Chrome Web Store. This takes a while.
pub fn fetch_from_store(id: &str, opener: &Opener, get: &Get) -> Result<Candidate, String> {
    let mut address = Url::parse(STORE).map_err(|error| error.to_string())?;
    address
        .query_pairs_mut()
        .append_pair("response", "redirect")
        .append_pair("acceptformat", "crx3")
        .append_pair("prodversion", CHROME)
        .append_pair("x", &format!("id={id}&installsource=ondemand&uc"));
    let package = get(&address, LARGEST_FILE as usize)
        .ok_or("The Chrome Web Store did not send it. Try again later.")?;
    if package.is_empty() {
        return Err("The Chrome Web Store does not have it for this browser.".into());
    }
    open(package, id, true, opener)
}

/// Whether one version comes after another. False if one of them is none.
pub(super) fn is_newer(one: &str, other: &str) -> bool {
    let numbers = |version: &str| {
        let mut numbers = [0_u32; 4];
        let parts: Vec<_> = version.split('.').collect();
        if parts.len() > numbers.len() {
            return None;
        }
        for (number, part) in numbers.iter_mut().zip(parts) {
            if !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *number = part.parse().ok()?;
        }
        Some(numbers)
    };
    match (numbers(one), numbers(other)) {
        (Some(one), Some(other)) => one.cmp(&other) == Ordering::Greater,
        _ => false,
    }
}

impl Extension {
    fn update_source(&self) -> Option<Url> {
        let source = Url::parse(self.manifest["update_url"].as_str()?).ok()?;
        (source.scheme() == "https").then_some(source)
    }
}

impl Extensions {
    fn wanted_updates(&self) -> Vec<Wanted> {
        let library = self.library.borrow();
        let records = library.saved.extensions.iter();
        let records = records.filter(|(id, record)| {
            record.is_program() && record.is_signed() && !self.is_unfinished(id)
        });
        let wanted = records.filter_map(|(id, record)| {
            let (version, source) = match self.get(id) {
                Some(it) => (it.extension.version.clone(), it.extension.update_source()?),
                None => {
                    let extension = self.load_record(id, record).ok()?;
                    (extension.version.clone(), extension.update_source()?)
                }
            };
            Some(Wanted {
                id: id.clone(),
                version: match &record.next {
                    Some(next) => next.version.clone(),
                    None => version,
                },
                source,
                declined: record.declined.clone(),
                mark: record.blocked.as_ref().map(|block| block.mark),
            })
        });
        wanted.collect()
    }

    fn signed_ids(&self) -> BTreeSet<String> {
        let library = self.library.borrow();
        let records = library.saved.extensions.iter();
        let signed = records.filter(|(_, record)| record.is_program() && record.is_signed());
        signed.map(|(id, _)| id.clone()).collect()
    }

    /// Takes over what the store says against an extension. Returns whether that has switched it
    /// off, which the user should hear about.
    pub fn set_mark(&self, id: &str, mark: Option<Mark>) -> Result<bool, String> {
        let record = self.library.borrow().saved.extensions.get(id).cloned();
        let Some(record) = record.filter(|record| record.is_program()) else {
            // It has been removed meanwhile.
            return Ok(false);
        };
        let old = record.blocked.as_ref();
        if old.map(|block| block.mark) == mark {
            return Ok(false);
        }
        let was_on = record.is_on || old.is_some_and(|old| old.was_on && !record.is_on);
        // Nobody else can have switched it off.
        let comes_back = mark.is_none() && record.is_malware() && was_on;
        // It stops even if that cannot be saved.
        if mark.is_some() {
            self.unload(id);
        }
        self.library
            .borrow_mut()
            .change(&self.storage_folder, |saved| {
                if let Some(record) = saved.extensions.get_mut(id) {
                    record.is_on &= mark.is_none();
                    record.blocked = mark.map(|mark| Block { mark, was_on });
                }
            })?;
        self.changes.set(self.changes.get() + 1);
        if comes_back {
            self.turn_on(id)?;
        }
        Ok(mark.is_some() && record.is_on)
    }

    /// Puts an update into place. None if it is of no use any more.
    pub fn stage_update(&self, update: Update) -> Result<Option<Staged>, String> {
        let Some(new) = &update.0.extension else {
            return Ok(None);
        };
        let id = new.id.clone();
        let Some((old, version)) = self.for_update(&update.0)? else {
            return Ok(None);
        };
        let added = permissions::added(&old, &new.all_access());
        if added.is_empty() {
            self.keep_update(update)?;
            if let Some(installed) = self.get(&id)
                && !installed.session.borrow().is_idle()
            {
                let event = json!([{ "version": version }]).to_string();
                let mut session = installed.session.borrow_mut();
                session.fire("runtime.onUpdateAvailable", &event, &|e| self.open(e));
            }
            return Ok(Some(Staged::Waits));
        }
        // Until the user says yes. It is not fetched again by itself.
        let mut library = self.library.borrow_mut();
        library.change(&self.storage_folder, |saved| {
            if let Some(record) = saved.extensions.get_mut(&id) {
                record.declined = Some(version.clone());
            }
        })?;
        let name = short_name(&new.name);
        let question = InstallQuestion {
            title: format!("Update {name} to version {}?", short_name(&version)),
            message: format!("The new version can also:\n• {}", added.join("\n• ")),
            icon: new.icon.clone(),
        };
        Ok(Some(Staged::Asks(question, update)))
    }

    /// The user has said yes to a version that wants more. It is used at once.
    pub fn accept_update(&self, update: Update) -> Result<(), String> {
        if self.for_update(&update.0)?.is_none() {
            return Ok(());
        }
        let id = update.0.extension.as_ref().map(|it| it.id.clone());
        self.keep_update(update)?;
        if let Some(id) = id {
            self.waiting_updates.borrow_mut().insert(id, true);
        }
        Ok(())
    }

    /// What the extension that is there may do, and the version of the new one. None if the new one
    /// does not belong in its place.
    fn for_update(&self, candidate: &Candidate) -> Result<Option<(super::Access, String)>, String> {
        let Some(new) = candidate.extension.as_ref().filter(|_| candidate.is_signed) else {
            return Ok(None);
        };
        let library = self.library.borrow();
        let record = library.saved.extensions.get(&new.id);
        let record = record.filter(|record| record.is_program() && record.is_signed());
        let Some(record) = record.filter(|_| !self.is_unfinished(&new.id)) else {
            return Ok(None);
        };
        let (version, access) = match self.get(&new.id) {
            Some(it) => (it.extension.version.clone(), it.extension.all_access()),
            None => {
                let old = self.load_record(&new.id, record);
                let old = old.map_err(|error| error.to_string())?;
                (old.version.clone(), old.all_access())
            }
        };
        let is_wanted = is_newer(&new.version, &version)
            && (record.next.as_ref()).is_none_or(|next| is_newer(&new.version, &next.version));
        Ok(is_wanted.then(|| (access, new.version.clone())))
    }

    fn keep_update(&self, Update(mut candidate): Update) -> Result<(), String> {
        let extension = candidate.extension.take().ok_or("There is no extension.")?;
        let folder = candidate.folder.file_name().unwrap_or_default();
        let next = Next {
            folder: folder.to_string_lossy().into_owned(),
            version: extension.version.clone(),
            is_from_store: candidate.is_from_store,
        };
        let mut before = None;
        self.library
            .borrow_mut()
            .change(&self.storage_folder, |saved| {
                if let Some(record) = saved.extensions.get_mut(&extension.id) {
                    before = record.next.replace(next);
                    record.declined = None;
                }
            })?;
        // Now the files belong to the list.
        candidate.folder = PathBuf::new();
        if let Some(before) = before {
            let _ = fs::remove_dir_all(program(&self.storage_folder, &before.folder));
        }
        self.waiting_updates
            .borrow_mut()
            .insert(extension.id, false);
        self.changes.set(self.changes.get() + 1);
        Ok(())
    }

    /// The newer version that is in place already.
    pub(super) fn waiting_version(&self, id: &str) -> Option<String> {
        let library = self.library.borrow();
        let next = library.saved.extensions.get(id)?.next.as_ref()?;
        Some(next.version.clone())
    }

    /// The extension starts itself anew, for the version that waits. False if there is none.
    pub(super) fn update_now(&self, id: &str) -> bool {
        let is_there = self.waiting_version(id).is_some();
        if is_there {
            // Not here, in the middle of a call from its own page.
            self.waiting_updates.borrow_mut().insert(id.into(), true);
        }
        is_there
    }

    /// Changes to the new versions of extensions that have nothing to do.
    pub(super) fn update_idle(&self) {
        if self.waiting_updates.borrow().is_empty() {
            return;
        }
        let is_ready = |(id, is_urgent): (&String, &bool)| {
            let installed = self.get(id);
            let is_idle = installed
                .is_none_or(|it| it.session.borrow().is_idle() && it.offscreen.borrow().is_none());
            (*is_urgent || is_idle).then(|| id.clone())
        };
        let waiting = self.waiting_updates.borrow();
        let ready: Vec<_> = waiting.iter().filter_map(is_ready).collect();
        drop(waiting);
        for id in ready {
            self.waiting_updates.borrow_mut().remove(&id);
            if let Err(error) = self.use_update(&id) {
                eprintln!("sanderling: could not update the extension {id}: {error}");
            }
        }
    }

    fn use_update(&self, id: &str) -> Result<(), String> {
        let record = self.library.borrow().saved.extensions.get(id).cloned();
        let Some((record, old)) = record.and_then(|old| Some((old.updated()?, old))) else {
            // It has been removed meanwhile.
            return Ok(());
        };
        let was_loaded = self.get(id).is_some();
        let result = self
            .load_record(id, &record)
            .map_err(|error| error.to_string())
            .and_then(|extension| {
                if was_loaded {
                    self.unload(id);
                    self.add(extension).map_err(|error| error.to_string())?;
                }
                Ok(())
            });
        let is_new = result.is_ok();
        let changed = self
            .library
            .borrow_mut()
            .change(&self.storage_folder, |saved| {
                if let Some(entry) = saved.extensions.get_mut(id) {
                    match is_new {
                        true => *entry = record.clone(),
                        false => entry.next = None,
                    }
                }
            });
        let unused = match (is_new, &old.next) {
            (true, _) => Some(old.folder(&self.storage_folder)),
            (false, Some(next)) => Some(program(&self.storage_folder, &next.folder)),
            (false, None) => None,
        };
        if let Some(unused) = unused.filter(|_| changed.is_ok()) {
            let _ = fs::remove_dir_all(unused);
        }
        if !is_new && was_loaded && self.get(id).is_none() {
            let extension = self.load_record(id, &old);
            let added = extension.and_then(|extension| self.add(extension));
            added.map_err(|error| error.to_string())?;
        }
        self.changes.set(self.changes.get() + 1);
        result.and(changed)
    }

    /// At the start nothing is in use.
    pub(super) fn use_waiting_updates(&self, library: &mut Library) {
        let records = library.saved.extensions.iter();
        let updated: Vec<_> = records
            .filter_map(|(id, record)| Some((id.clone(), record.updated()?)))
            .collect();
        if updated.is_empty() {
            return;
        }
        let result = library.change(&self.storage_folder, |saved| {
            for (id, record) in updated {
                let new = self.load_record(&id, &record);
                let Some(entry) = saved.extensions.get_mut(&id) else {
                    continue;
                };
                match new {
                    Ok(_) => *entry = record,
                    Err(error) => {
                        eprintln!("sanderling: could not update the extension {id}: {error}");
                        entry.next = None;
                    }
                }
            }
        });
        if let Err(error) = result {
            eprintln!("sanderling: updates of extensions: {error}");
        }
    }
}

fn program(storage_folder: &Path, folder: &str) -> PathBuf {
    storage_folder.join(super::library::PROGRAMS).join(folder)
}

impl Record {
    /// With the version that waits, if there is one.
    fn updated(&self) -> Option<Self> {
        let next = self.next.as_ref()?;
        let Place::Program { from, .. } = &self.place else {
            return None;
        };
        Some(Self {
            place: Place::Program {
                folder: next.folder.clone(),
                is_signed: true,
                from: from.clone(),
                is_from_store: next.is_from_store,
            },
            is_on: self.is_on,
            next: None,
            declined: None,
            blocked: self.blocked.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "dbepggeogbaibhgnhhndojpepiihcmeb";

    #[test]
    fn versions() {
        assert!(is_newer("1.10", "1.9"));
        assert!(is_newer("2", "1.9.9.9"));
        assert!(is_newer("1.0.1", "1"));
        assert!(!is_newer("1.0", "1"));
        assert!(!is_newer("1.9", "1.10"));
        for bad in ["", "1.", "a", "-1", "+2", "1.2.3.4.5", "99999999999"] {
            assert!(!is_newer(bad, "0") && !is_newer("1", bad), "{bad}");
        }
    }

    #[test]
    fn pages_of_the_store() {
        let id = |page: &str| store_id(&Url::parse(page).unwrap());
        for page in [
            "https://chromewebstore.google.com/detail/vimium/ID",
            "https://chromewebstore.google.com/detail/vimium/ID/reviews?hl=en",
            "https://chromewebstore.google.com/detail/ID",
            "https://chrome.google.com/webstore/detail/vimium/ID",
        ] {
            assert_eq!(id(&page.replace("ID", ID)).as_deref(), Some(ID), "{page}");
        }
        for page in [
            "https://chromewebstore.google.com/category/ID",
            "https://chromewebstore.google.com/detail/vimium/abc",
            "http://chromewebstore.google.com/detail/vimium/ID",
            "https://chromewebstore.google.com.example/detail/vimium/ID",
            "https://a.example/detail/vimium/ID",
        ] {
            assert_eq!(id(&page.replace("ID", ID)), None, "{page}");
        }
    }

    #[test]
    fn answers() {
        let answer = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <gupdate xmlns="http://www.google.com/update2/response" protocol="2.0">
              <daystart elapsed_days="7303"/>
              <app appid="{ID}" status="ok">
                <updatecheck codebase="https://a.example/1.crx?a=1&amp;b=2" version="2.4.2" status="ok"/>
              </app>
              <app appid="same"><updatecheck status="noupdate"/></app>
              <app appid="bad"><updatecheck _esbAllowlist="false" _malware="true" status="noupdate"/></app>
              <app appid="odd"><updatecheck _malware="false" _policy_violation="true" status="noupdate"/></app>
              <app appid="newer"><updatecheck codebase="b" version="3" prodversionmin="900"/></app>
            </gupdate>"#
        );
        let offers = read_offers(answer.as_bytes()).unwrap();
        let offer = |id| offers[id].offer.as_ref().unwrap();
        assert_eq!(offers.len(), 5);
        assert_eq!(offer(ID).version, "2.4.2");
        assert_eq!(offer(ID).package, "https://a.example/1.crx?a=1&b=2");
        assert!(offer(ID).is_for_this_browser && !offer("newer").is_for_this_browser);
        assert!(offers["same"].offer.is_none() && offers["bad"].offer.is_none());
        let marks = [ID, "same", "bad", "odd"].map(|id| offers[id].mark);
        assert_eq!(
            marks,
            [None, None, Some(Mark::Malware), Some(Mark::AgainstRules)]
        );
        assert!(read_offers(b"<html/>").is_err());
        assert!(read_offers(b"not found").is_err());
        assert!(read_offers(b"\xff").is_err());
    }

    /// The key of its maker is right, but the store has not signed it.
    #[test]
    fn packages_without_the_signature_of_the_store() {
        let folder = std::env::temp_dir().join(format!("sanderling-store-{}", std::process::id()));
        let opener = Extensions::new(folder.clone(), "en-US".into()).opener();
        let bytes = include_bytes!("../../tests/installing/tool-1.0.crx");
        let id = Package::from_bytes(bytes.to_vec())
            .unwrap()
            .signed_id
            .unwrap();
        assert!(open(bytes.to_vec(), &id, false, &opener).is_ok());
        let error = |result: Result<Candidate, String>| result.err().unwrap();
        assert!(error(open(bytes.to_vec(), &id, true, &opener)).contains("Web Store"));
        assert!(error(open(bytes.to_vec(), ID, false, &opener)).contains("own maker"));
        let get = |answer: Option<&'static [u8]>| -> Get {
            Box::new(move |_, _| answer.map(<[u8]>::to_vec))
        };
        assert!(error(fetch_from_store(&id, &opener, &get(Some(bytes)))).contains("Web Store"));
        assert!(error(fetch_from_store(&id, &opener, &get(Some(b"")))).contains("does not have"));
        assert!(error(fetch_from_store(&id, &opener, &get(None))).contains("did not send"));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn only_the_store_marks_extensions() {
        let folder = std::env::temp_dir().join(format!("sanderling-marks-{}", std::process::id()));
        let opener = Extensions::new(folder, "en-US".into()).opener();
        let marks = |source: &str, mark: Option<Mark>, says: &str| {
            // Malware is not updated, whatever the answer has.
            let answer = format!(
                "<gupdate><app appid='{ID}'><updatecheck {says} version='2' \
                 codebase='https://a.example/a.crx'/></app></gupdate>"
            );
            let get: Get = Box::new(move |url, _| {
                let is_question = url.path() != "/a.crx";
                is_question.then(|| answer.clone().into_bytes())
            });
            let wanted = Wanted {
                id: ID.into(),
                version: "1".into(),
                source: Url::parse(source).unwrap(),
                declined: None,
                mark,
            };
            let mut news = Vec::new();
            look(&[wanted], false, &opener, &get, |result| {
                news.push(match result {
                    Ok(News::Mark(_, mark)) => format!("{mark:?}"),
                    Ok(News::Update(_)) => "update".into(),
                    // There is no package.
                    Err(_) => "tried".into(),
                });
            });
            news
        };
        let malware = Some(Mark::Malware);
        assert_eq!(marks(STORE, None, "_malware='true'"), ["Some(Malware)"]);
        assert!(marks(STORE, malware, "_malware='true'").is_empty());
        assert_eq!(marks(STORE, malware, ""), ["None", "tried"]);
        let unwanted = marks(STORE, None, "_potentially_uws='true'");
        assert_eq!(unwanted, ["Some(Unwanted)", "tried"]);
        assert_eq!(
            marks("https://a.example/", None, "_malware='true'"),
            ["tried"]
        );
    }

    #[test]
    fn many_extensions_are_asked_about_in_parts() {
        let source = Url::parse(STORE).unwrap();
        let list: Vec<_> = (0..100)
            .map(|_| Wanted {
                id: ID.into(),
                version: "1.2.3".into(),
                source: source.clone(),
                declined: None,
                mark: None,
            })
            .collect();
        let questions = questions(&source, &list.iter().collect::<Vec<_>>());
        assert!(questions.len() > 1);
        let asked: usize = questions.iter().map(|(_, list)| list.len()).sum();
        assert_eq!(asked, 100);
        for (address, list) in &questions {
            assert!(address.as_str().len() <= LONGEST_ADDRESS);
            let count = address
                .query_pairs()
                .filter(|(name, _)| name == "x")
                .count();
            assert_eq!(count, list.len());
        }
        let first = questions[0].0.as_str();
        assert!(
            first.contains(&format!("x=id%3D{ID}%26v%3D1.2.3%26uc")),
            "{first}"
        );
    }

    #[test]
    fn new_permissions() {
        let access = |permissions: &[&str], origins: &[&str]| super::super::Access {
            permissions: permissions.iter().map(|&it| it.to_owned()).collect(),
            origins: origins.iter().map(|&it| it.to_owned()).collect(),
        };
        let old = access(&["tabs", "storage"], &["https://*.a.example/*"]);
        let added = |permissions: &[&str], origins: &[&str]| {
            permissions::added(&old, &access(permissions, origins))
        };
        assert!(
            added(
                &["tabs", "alarms", "webNavigation"],
                &["https://b.a.example/c"]
            )
            .is_empty()
        );
        assert!(added(&[], &[]).is_empty());
        assert_eq!(
            added(&["tabs"], &["https://*.a.example/*", "https://b.example/*"]),
            ["read and change everything on b.example"]
        );
        assert_eq!(
            added(&["bookmarks"], &[]),
            ["read and change your bookmarks"]
        );
        assert_eq!(added(&[], &["<all_urls>"]).len(), 1);
    }
}
