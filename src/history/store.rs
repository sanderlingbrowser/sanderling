//! Keeps the history in a file. All of this runs on its own thread, because disks can be slow.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use sanderling_store::redb::{
    self, Key, ReadableTable, ReadableTableMetadata, Table, TableDefinition, Value,
    WriteTransaction,
};
use sanderling_store::{Store as Tables, earlier, sqlite};
use url::Url;

use sanderling::extensions::{PastQuery, Visited};

use super::index::{Index, Page, add_ranks, hash, host, rank};
use super::{LINK, TYPED, keepable, now};

/// More pages than this are not kept. Those that are used least go first.
const MOST_PAGES: usize = 100_000;
/// How long to wait for another window that is writing. What cannot be written until then is lost,
/// and closing the browser takes as long, so this is for a disk or computer that is very busy.
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// The most memory that the file takes while it is open, in bytes.
const CACHE_SIZE: usize = 16 * 1024 * 1024;
/// How many icons an import looks up.
const MOST_ICONS: usize = 3000;

pub enum Task {
    Visit {
        page: Page,
        time: i64,
        weight: f64,
    },
    Describe {
        url: String,
        title: String,
        about: String,
    },
    /// The user has typed something and then chosen a page.
    Choose {
        typed: String,
        url: String,
        time: i64,
    },
    Forget(String),
    /// Everything since a time, or everything there is.
    Clear(Option<i64>),
    /// Reads it all again.
    Reload(u64),
    /// Does so only if another window of the browser has changed something.
    Refresh(u64),
    /// Adds the history in the folder of another browser's profile.
    Import(PathBuf, u64),
    KeepIcon {
        host: String,
        icon: String,
    },
    FindIcons(Vec<String>),
    ClearBetween(i64, i64),
    Find(PastQuery, Sender<Vec<Visited>>),
    FindVisits(String, Sender<Vec<i64>>),
}

impl Task {
    /// Whether it only writes, and has no answer.
    fn is_write(&self) -> bool {
        match self {
            Self::Visit { .. }
            | Self::Describe { .. }
            | Self::Choose { .. }
            | Self::Forget(_)
            | Self::Clear(_)
            | Self::ClearBetween(..)
            | Self::KeepIcon { .. } => true,
            Self::Reload(_) | Self::Refresh(_) | Self::Import(..) | Self::FindIcons(_) => false,
            Self::Find(..) | Self::FindVisits(..) => false,
        }
    }
}

pub enum Answer {
    Loaded(Box<Loaded>),
    /// How many pages an import has added, or what went wrong.
    Imported(std::result::Result<usize, String>),
    /// By host.
    Icons(Vec<(String, Option<String>)>),
}

pub struct Loaded {
    /// The number that came with the task. The first is 0.
    pub number: u64,
    pub index: Index,
    pub choices: Choices,
}

/// What was chosen after typing something, as the hash of its address and a rank.
#[derive(Default)]
pub struct Choices(BTreeMap<String, Vec<(u64, f32)>>);

impl Choices {
    pub fn add(&mut self, typed: &str, url: u64, new: f32) {
        let choices = self.0.entry(typed.to_owned()).or_default();
        match choices.iter_mut().find(|(other, _)| *other == url) {
            Some((_, rank)) => *rank = add_ranks(*rank, new),
            None => choices.push((url, new)),
        }
    }

    /// What was chosen before when something like this was typed, with how much of that is typed
    /// already.
    pub fn after(&self, typed: &str) -> Vec<(u64, f32, f32)> {
        /// There are never as many, unless only one letter is typed.
        const MOST: usize = 200;
        if typed.is_empty() {
            return Vec::new();
        }
        self.0
            .range::<str, _>((Bound::Included(typed), Bound::Unbounded))
            .take_while(|(before, _)| before.starts_with(typed))
            .take(MOST)
            .flat_map(|(before, choices)| {
                let part = typed.len() as f32 / before.len() as f32;
                choices.iter().map(move |(url, rank)| (*url, *rank, part))
            })
            .collect()
    }
}

/// The pages by address.
const IDS: TableDefinition<&str, u64> = TableDefinition::new("ids");
/// The address, the title and what the page is about.
const PAGES: TableDefinition<u64, (&str, &str, &str)> = TableDefinition::new("pages");
/// How much each visit counts, by the page and the time in milliseconds since 1970.
const VISITS: TableDefinition<(u64, i64), f64> = TableDefinition::new("visits");
/// What was typed before a page was chosen, by the page and the time.
const CHOICES: TableDefinition<(u64, i64, &str), ()> = TableDefinition::new("choices");
/// A PNG in base64 for each host.
const ICONS: TableDefinition<&str, &str> = TableDefinition::new("icons");
/// How often something was changed, so that other windows notice.
const CHANGES: TableDefinition<(), u64> = TableDefinition::new("changes");

/// The file of the first versions.
const EARLIER_FILE: &str = "history.sqlite3";

#[derive(Debug)]
pub enum Error {
    File(Box<redb::Error>),
    /// The history of the first versions, or of another browser.
    Other(sqlite::Error),
    /// Another window has not finished in time.
    Busy,
}

type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(error) => write!(to, "{error}"),
            Self::Other(error) => write!(to, "{error}"),
            Self::Busy => write!(to, "another window is writing"),
        }
    }
}

impl From<sqlite::Error> for Error {
    fn from(error: sqlite::Error) -> Self {
        Self::Other(error)
    }
}

macro_rules! from_errors_of_redb {
    ($($error:ty),*) => {
        $(impl From<$error> for Error {
            fn from(error: $error) -> Self {
                Self::File(Box::new(error.into()))
            }
        })*
    };
}

from_errors_of_redb!(
    redb::Error,
    redb::CommitError,
    redb::StorageError,
    redb::TableError,
    std::io::Error
);

pub fn run(path: PathBuf, tasks: Receiver<Task>, answers: Sender<Answer>, wake: impl Fn()) {
    let mut store = Store { path, changes: 0 };
    let answer = |answer: Result<Answer>| match answer {
        Ok(answer) => {
            // This fails only when the browser is closing.
            let _ = answers.send(answer);
            wake();
        }
        Err(error) => eprintln!("sanderling: could not read the history: {error}"),
    };
    answer(store.load(0));
    let mut next = None;
    while let Some(task) = next.take().or_else(|| tasks.recv().ok()) {
        match task {
            Task::Refresh(number) => {
                if store.is_changed_elsewhere() {
                    answer(store.load(number));
                }
            }
            Task::Reload(number) => answer(store.load(number)),
            Task::Import(folder, number) => {
                let added = store.import(&folder);
                answer(Ok(Answer::Imported(
                    added.map_err(|error| error.to_string()),
                )));
                answer(store.load(number));
            }
            Task::FindIcons(hosts) => answer(store.icons(hosts)),
            Task::Find(query, to) => {
                // An extension that has gone does not wait any more.
                let _ = to.send(store.find(&query).unwrap_or_else(|error| {
                    eprintln!("sanderling: could not read the history: {error}");
                    Vec::new()
                }));
                wake();
            }
            Task::FindVisits(url, to) => {
                let _ = to.send(store.visits(&url).unwrap_or_default());
                wake();
            }
            task => {
                // All that is waiting is written at once. Each time costs a wait for the disk, and
                // keeps other windows from writing.
                let mut writes = vec![task];
                for task in tasks.try_iter() {
                    if !task.is_write() {
                        next = Some(task);
                        break;
                    }
                    writes.push(task);
                }
                store.write_all(&writes);
            }
        }
    }
}

/// Other processes use the same file, such as the one with the private windows. redb lets only one
/// have it open, so it is open only while something is read or written.
struct Store {
    path: PathBuf,
    /// The number in `CHANGES` when this last read or wrote.
    changes: u64,
}

/// The open file. As long as this is there, all others wait.
struct Open {
    tables: Arc<Tables>,
    path: PathBuf,
    /// What makes the others wait. The file with the history can be replaced, so it cannot be used
    /// for that.
    _lock: File,
}

impl Drop for Open {
    fn drop(&mut self) {
        // Before the next one may open it.
        self.tables.close();
    }
}

impl Open {
    fn new(path: &Path) -> Result<Self> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < LONGEST_WAIT => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => return Err(Error::Busy),
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let open = Self {
            tables: Tables::open(path, CACHE_SIZE)?,
            path: path.to_owned(),
            _lock: lock,
        };
        open.prepare()?;
        Ok(open)
    }

    fn earlier_file(&self) -> PathBuf {
        self.path.with_file_name(EARLIER_FILE)
    }

    /// Makes the tables, and takes over the history of an earlier version.
    fn prepare(&self) -> Result<()> {
        let is_new = match self.tables.read()?.open_table(CHANGES) {
            Ok(_) => false,
            Err(redb::TableError::TableDoesNotExist(_)) => true,
            Err(error) => return Err(error.into()),
        };
        if is_new {
            let change = self.tables.change()?;
            History::open(&change)?;
            self.tables.commit_now(change)?;
        }
        let old = self.earlier_file();
        if earlier::is_due(&self.tables, EARLIER_FILE, &old)? {
            let mut change = self.tables.change()?;
            let result = History::open(&change)?.carry_over(&old);
            let is_damaged = match &result {
                Ok(()) => false,
                Err(Error::Other(sqlite::Error::Io(_)) | Error::File(_)) => {
                    // It may work the next time. Until then, there is what is here.
                    eprintln!("sanderling: could not take over the history: {result:?}");
                    return Ok(());
                }
                Err(error) => {
                    eprintln!("sanderling: could not take over the history: {error}");
                    drop(change);
                    change = self.tables.change()?;
                    true
                }
            };
            earlier::note(&change, EARLIER_FILE, &old, is_damaged)?;
            self.tables.commit_now(change)?;
        }
        Ok(())
    }

    fn changes(&self) -> Result<u64> {
        let changes = self.tables.read()?.open_table(CHANGES)?;
        Ok(changes.get(())?.map_or(0, |changes| changes.value()))
    }

    /// Changes something. All of it is written, or nothing if there is an error.
    fn change<T>(&self, run: impl FnOnce(&mut History<'_>) -> Result<T>) -> Result<T> {
        let change = self.tables.change()?;
        let result = {
            let mut history = History::open(&change)?;
            let result = run(&mut history)?;
            history.count_change()?;
            result
        };
        self.tables.commit_now(change)?;
        Ok(result)
    }

    /// Writes everything into a new file. redb leaves what was deleted in the old one until
    /// something else needs the place.
    fn rewrite(self) -> Result<()> {
        if self.tables.is_in_memory() {
            // The key for the file is locked.
            return Ok(());
        }
        // It is no longer needed, and it has what was deleted too.
        earlier::delete(&self.earlier_file());
        let new = self.path.with_extension("new.redb");
        // From a time when this was cut short.
        let _ = std::fs::remove_file(&new);
        let to = Tables::open(&new, CACHE_SIZE)?;
        let result = (|| {
            let change = to.change()?;
            copy(&self.tables, &change, IDS)?;
            copy(&self.tables, &change, PAGES)?;
            copy(&self.tables, &change, VISITS)?;
            copy(&self.tables, &change, CHOICES)?;
            copy(&self.tables, &change, ICONS)?;
            copy(&self.tables, &change, CHANGES)?;
            Ok(to.commit_now(change)?)
        })();
        to.close();
        self.tables.close();
        Ok(result.and_then(|()| std::fs::rename(&new, &self.path).map_err(Error::from))?)
    }
}

fn copy<K: Key + 'static, V: Value + 'static>(
    from: &Tables,
    to: &WriteTransaction,
    table: TableDefinition<K, V>,
) -> Result<()> {
    let from = from.read()?.open_table(table)?;
    let mut to = to.open_table(table)?;
    for entry in from.iter()? {
        let (key, value) = entry?;
        to.insert(key.value(), value.value())?;
    }
    Ok(())
}

impl Store {
    fn is_changed_elsewhere(&self) -> bool {
        let changes = Open::new(&self.path).and_then(|open| open.changes());
        changes.is_ok_and(|changes| changes != self.changes)
    }

    /// Reads everything.
    fn load(&mut self, number: u64) -> Result<Answer> {
        let open = Open::new(&self.path)?;
        self.changes = open.changes()?;
        let read = open.tables.read()?;
        let mut ranks: HashMap<u64, (f32, bool)> = HashMap::new();
        for visit in read.open_table(VISITS)?.iter()? {
            let (key, weight) = visit?;
            let ((page, time), weight) = (key.value(), weight.value());
            let new = rank(time, weight);
            let is_chosen = weight >= TYPED;
            ranks
                .entry(page)
                .and_modify(|(rank, chosen)| {
                    *rank = add_ranks(*rank, new);
                    *chosen |= is_chosen;
                })
                .or_insert((new, is_chosen));
        }
        let mut pages = Vec::with_capacity(ranks.len());
        let mut hashes = HashMap::new();
        for page in read.open_table(PAGES)?.iter()? {
            let (id, page) = page?;
            let (id, (url, title, about)) = (id.value(), page.value());
            hashes.insert(id, hash(url));
            if let Some((rank, is_chosen)) = ranks.get(&id) {
                let page = Page {
                    url: url.to_owned(),
                    title: title.to_owned(),
                    about: about.to_owned(),
                    rank: *rank,
                    is_chosen: *is_chosen,
                };
                pages.push((id, page));
            }
        }
        drop(ranks);
        if pages.len() > MOST_PAGES {
            pages.sort_by(|(_, a), (_, b)| b.rank.total_cmp(&a.rank));
            open.change(|history| {
                for (id, _) in pages.drain(MOST_PAGES..) {
                    hashes.remove(&id);
                    history.delete(id)?;
                }
                Ok(())
            })?;
            self.changes = open.changes()?;
        }

        let mut choices = Choices::default();
        for choice in read.open_table(CHOICES)?.iter()? {
            let choice = choice?.0;
            let (page, time, typed) = choice.value();
            if let Some(url) = hashes.get(&page) {
                choices.add(typed, *url, rank(time, 1.0));
            }
        }
        drop(open);
        let index = Index::new(pages.into_iter().map(|(_, page)| page).collect());
        Ok(Answer::Loaded(Box::new(Loaded {
            number,
            index,
            choices,
        })))
    }

    fn write_all(&mut self, tasks: &[Task]) {
        let report = |error| eprintln!("sanderling: could not save the history: {error}");
        match self.write(tasks) {
            // One of them may be at fault, which should not cost the others.
            Err(error) if tasks.len() > 1 && !matches!(error, Error::Busy) => {
                for task in tasks {
                    if let Err(error) = self.write(std::slice::from_ref(task)) {
                        report(error);
                    }
                }
            }
            Err(error) => report(error),
            Ok(()) => {}
        }
    }

    /// Writes all of them or none.
    fn write(&mut self, tasks: &[Task]) -> Result<()> {
        let clears_all = tasks.iter().any(|task| matches!(task, Task::Clear(None)));
        if clears_all && sanderling_vault::is_locked(&self.path) {
            // What cannot be read can still be deleted.
            let _ = std::fs::remove_file(&self.path);
            sanderling_store::were_deleted(&self.path);
        }
        let open = Open::new(&self.path)?;
        let before = open.changes()?;
        open.change(|history| tasks.iter().try_for_each(|task| history.apply(task)))?;
        // What other windows have written since is still to be read.
        if self.changes == before {
            self.changes = open.changes()?;
        }
        if tasks
            .iter()
            .any(|task| matches!(task, Task::Forget(_) | Task::Clear(_) | Task::ClearBetween(..)))
        {
            open.rewrite()?;
        }
        Ok(())
    }

    /// The pages that were visited between two times, the last one first.
    fn find(&self, query: &PastQuery) -> Result<Vec<Visited>> {
        let open = Open::new(&self.path)?;
        let read = open.tables.read()?;
        // The last visit in that time and of all, how many there are, and how many were typed.
        let mut found: HashMap<u64, (Option<i64>, i64, usize, usize)> = HashMap::new();
        for visit in read.open_table(VISITS)?.iter()? {
            let (key, weight) = visit?;
            let (page, time) = key.value();
            let (within, last, visits, typed) = found.entry(page).or_default();
            if (query.from..query.to).contains(&time) {
                *within = (*within).max(Some(time));
            }
            *last = (*last).max(time);
            *visits += 1;
            *typed += usize::from(weight.value() >= TYPED);
        }
        let mut found: Vec<_> = found.into_iter().filter(|(_, it)| it.0.is_some()).collect();
        found.sort_by_key(|(_, (within, ..))| std::cmp::Reverse(*within));
        let words = query.text.to_lowercase();
        let words: Vec<_> = words.split_whitespace().collect();
        let table = read.open_table(PAGES)?;
        let mut pages = Vec::new();
        for (id, (_, last, visits, typed)) in found {
            if pages.len() >= query.most {
                break;
            }
            let Some(page) = table.get(id)? else { continue };
            let (url, title, _) = page.value();
            let text = format!("{url} {title}").to_lowercase();
            if words.iter().all(|word| text.contains(word)) {
                pages.push(Visited {
                    url: url.to_owned(),
                    title: title.to_owned(),
                    last,
                    visits,
                    typed,
                });
            }
        }
        Ok(pages)
    }

    /// When the user was on a page.
    fn visits(&self, url: &str) -> Result<Vec<i64>> {
        let open = Open::new(&self.path)?;
        let read = open.tables.read()?;
        let Some(id) = read.open_table(IDS)?.get(url)?.map(|id| id.value()) else {
            return Ok(Vec::new());
        };
        let table = read.open_table(VISITS)?;
        let visits = table.range((id, i64::MIN)..=(id, i64::MAX))?;
        visits.map(|visit| Ok(visit?.0.value().1)).collect()
    }

    fn icons(&self, hosts: Vec<String>) -> Result<Answer> {
        let open = Open::new(&self.path)?;
        let table = open.tables.read()?.open_table(ICONS)?;
        let mut icons = Vec::new();
        for host in hosts {
            let icon = table.get(&*host)?.map(|icon| icon.value().to_owned());
            icons.push((host, icon));
        }
        Ok(Answer::Icons(icons))
    }

    /// Adds the visits of another browser, based on Chromium. Doing it twice adds nothing.
    /// Returns how many pages are new.
    fn import(&mut self, folder: &Path) -> Result<usize> {
        // The other browser can be running, and have the file open.
        let other = sqlite::Database::open(&folder.join("History"))?;
        let mut pages = HashMap::new();
        other
            .table("urls", &["id", "url", "title", "hidden"])?
            .each(|row| {
                let url = Url::parse(&row.text(1)?).ok();
                if row.integer(3)? == 0
                    && let Some(url) = url.and_then(|url| keepable(&url))
                {
                    pages.insert(row.integer(0)?, (url, row.text(2)?));
                }
                Ok(())
            })?;
        let latest = now();
        let mut visits = Vec::new();
        other
            .table("visits", &["url", "visit_time", "transition"])?
            .each(|row| {
                let page = row.integer(0)?;
                if let Some(weight) = weight(row.integer(2)?)
                    && pages.contains_key(&page)
                {
                    // Chromium counts microseconds since 1601.
                    let time = row.integer(1)? / 1000 - 11_644_473_600_000;
                    visits.push((page, time.min(latest), weight));
                }
                Ok(())
            })?;
        // The best page of each host, for its icon.
        let mut hosts: HashMap<&str, &str> = HashMap::new();
        for (page, ..) in &visits {
            let url = &*pages[page].0;
            if let Some(host) = host(url) {
                let shortest = hosts.entry(host).or_insert(url);
                if url.len() < shortest.len() {
                    *shortest = url;
                }
            }
        }
        let icons = crate::import::Icons::open(&folder.join("Favicons"));
        let icons: Vec<_> = icons
            .iter()
            .flat_map(|icons| {
                let hosts = hosts.iter().take(MOST_ICONS);
                hosts.filter_map(|(host, url)| Some((*host, icons.of(url)?)))
            })
            .collect();

        Open::new(&self.path)?.change(|history| {
            let before = history.pages.len()?;
            let mut noted: HashMap<i64, u64> = HashMap::new();
            for (page, time, weight) in &visits {
                let id = match noted.get(page) {
                    Some(id) => *id,
                    None => {
                        let (url, title) = &pages[page];
                        let id = history.note_page(url, title, "")?;
                        noted.insert(*page, id);
                        id
                    }
                };
                history.note_visit(id, *time, *weight)?;
            }
            for (host, icon) in &icons {
                if history.icons.get(host)?.is_none() {
                    history.icons.insert(host, &**icon)?;
                }
            }
            Ok((history.pages.len()? - before) as usize)
        })
    }
}

/// How much a visit in another browser is worth. None for what the user has not gone to.
fn weight(transition: i64) -> Option<f64> {
    const END_OF_REDIRECTS: i64 = 0x2000_0000;
    if transition & END_OF_REDIRECTS == 0 {
        return None;
    }
    match transition & 0xff {
        // Typed, or from a bookmark.
        1 | 2 => Some(TYPED),
        // Frames in pages, and pages that were loaded again.
        3 | 4 | 8 => None,
        _ => Some(LINK),
    }
}

/// The tables during a change.
struct History<'a> {
    ids: Table<'a, &'static str, u64>,
    pages: Table<'a, u64, (&'static str, &'static str, &'static str)>,
    visits: Table<'a, (u64, i64), f64>,
    choices: Table<'a, (u64, i64, &'static str), ()>,
    icons: Table<'a, &'static str, &'static str>,
    changes: Table<'a, (), u64>,
}

/// Everything that belongs to a page, in a table that has the time next.
fn of_page(page: u64) -> std::ops::Range<(u64, i64)> {
    (page, i64::MIN)..(page + 1, i64::MIN)
}

impl<'a> History<'a> {
    fn open(change: &'a WriteTransaction) -> Result<Self> {
        Ok(Self {
            ids: change.open_table(IDS)?,
            pages: change.open_table(PAGES)?,
            visits: change.open_table(VISITS)?,
            choices: change.open_table(CHOICES)?,
            icons: change.open_table(ICONS)?,
            changes: change.open_table(CHANGES)?,
        })
    }

    fn count_change(&mut self) -> Result<()> {
        let changes = self.changes.get(())?.map_or(0, |changes| changes.value());
        self.changes.insert((), changes + 1)?;
        Ok(())
    }

    fn apply(&mut self, task: &Task) -> Result<()> {
        match task {
            Task::Visit { page, time, weight } => {
                let id = self.note_page(&page.url, &page.title, &page.about)?;
                self.note_visit(id, *time, *weight)?;
            }
            Task::Describe { url, title, about } => {
                if let Some(id) = self.find(url)? {
                    self.describe(id, title, about)?;
                }
            }
            Task::Choose { typed, url, time } => {
                if let Some(id) = self.find(url)? {
                    self.choices.insert((id, *time, &**typed), ())?;
                }
            }
            Task::Forget(url) => {
                if let Some(id) = self.find(url)? {
                    self.delete(id)?;
                }
                self.delete_lost_icons()?;
            }
            Task::Clear(since) => {
                self.clear(since.unwrap_or(i64::MIN)..=i64::MAX)?;
            }
            Task::ClearBetween(from, to) => self.clear(*from..=*to)?,
            Task::KeepIcon { host, icon } => {
                self.icons.insert(&**host, &**icon)?;
            }
            Task::Reload(_) | Task::Refresh(_) | Task::Import(..) | Task::FindIcons(_) => {}
            Task::Find(..) | Task::FindVisits(..) => {}
        }
        Ok(())
    }

    /// Deletes what was visited in this time.
    fn clear(&mut self, times: std::ops::RangeInclusive<i64>) -> Result<()> {
        self.visits.retain(|(_, time), _| !times.contains(&time))?;
        self.choices.retain(|(_, time, _), ()| !times.contains(&time))?;
        let mut left = HashSet::new();
        for visit in self.visits.iter()? {
            left.insert(visit?.0.value().0);
        }
        self.pages.retain(|id, _| left.contains(&id))?;
        self.ids.retain(|_, id| left.contains(&id))?;
        self.choices.retain(|(id, ..), ()| left.contains(&id))?;
        self.delete_lost_icons()?;
        Ok(())
    }

    fn find(&self, url: &str) -> Result<Option<u64>> {
        Ok(self.ids.get(url)?.map(|id| id.value()))
    }

    /// Returns the number of a page, which is new if it was not there.
    fn note_page(&mut self, url: &str, title: &str, about: &str) -> Result<u64> {
        if let Some(id) = self.find(url)? {
            self.describe(id, title, about)?;
            return Ok(id);
        }
        let id = self.pages.last()?.map_or(1, |(last, _)| last.value() + 1);
        self.pages.insert(id, (url, title, about))?;
        self.ids.insert(url, id)?;
        Ok(id)
    }

    /// What is empty stays as it was.
    fn describe(&mut self, id: u64, title: &str, about: &str) -> Result<()> {
        let Some(before) = self.pages.get(id)?.map(|page| {
            let (url, title, about) = page.value();
            [url, title, about].map(str::to_owned)
        }) else {
            return Ok(());
        };
        let [url, old_title, old_about] = &before;
        let title = if title.is_empty() { old_title } else { title };
        let about = if about.is_empty() { old_about } else { about };
        if (title, about) != (&**old_title, &**old_about) {
            self.pages.insert(id, (&**url, title, about))?;
        }
        Ok(())
    }

    fn note_visit(&mut self, page: u64, time: i64, weight: f64) -> Result<()> {
        if self.visits.get((page, time))?.is_none() {
            self.visits.insert((page, time), weight)?;
        }
        Ok(())
    }

    fn delete(&mut self, page: u64) -> Result<()> {
        self.visits.retain_in(of_page(page), |_, _| false)?;
        let range = of_page(page);
        let range = (range.start.0, range.start.1, "")..(range.end.0, range.end.1, "");
        self.choices.retain_in(range, |_, _| false)?;
        let removed = self.pages.remove(page)?;
        if let Some(removed) = removed {
            self.ids.remove(removed.value().0)?;
        }
        Ok(())
    }

    /// An icon tells where the user has been, so it goes with the last page of its host.
    fn delete_lost_icons(&mut self) -> Result<()> {
        let mut hosts = HashSet::new();
        for page in self.ids.iter()? {
            if let Some(host) = host(page?.0.value()) {
                hosts.insert(host.to_owned());
            }
        }
        self.icons.retain(|host, _| hosts.contains(host))?;
        Ok(())
    }

    /// Adds what an earlier version has kept.
    fn carry_over(&mut self, path: &Path) -> Result<()> {
        let old = sqlite::Database::open(path)?;
        let mut pages = Vec::new();
        old.table("pages", &["id", "url", "title", "about"])?
            .each(|row| {
                pages.push((row.integer(0)?, [row.text(1)?, row.text(2)?, row.text(3)?]));
                Ok(())
            })?;
        let mut visits = Vec::new();
        old.table("visits", &["page", "time", "weight"])?
            .each(|row| {
                visits.push((row.integer(0)?, row.integer(1)?, row.real(2)?));
                Ok(())
            })?;
        let mut choices = Vec::new();
        old.table("choices", &["typed", "page", "time"])?
            .each(|row| {
                choices.push((row.integer(1)?, row.integer(2)?, row.text(0)?));
                Ok(())
            })?;
        let mut icons = Vec::new();
        old.table("icons", &["host", "icon"])?.each(|row| {
            icons.push((row.text(0)?, row.text(1)?));
            Ok(())
        })?;

        let mut ids = HashMap::new();
        for (id, [url, title, about]) in &pages {
            ids.insert(*id, self.note_page(url, title, about)?);
        }
        for (page, time, weight) in visits {
            if let Some(id) = ids.get(&page) {
                self.note_visit(*id, time, weight)?;
            }
        }
        for (page, time, typed) in choices {
            if let Some(id) = ids.get(&page) {
                self.choices.insert((*id, time, &*typed), ())?;
            }
        }
        for (host, icon) in icons {
            self.icons.insert(&*host, &*icon)?;
        }
        self.count_change()
    }
}
