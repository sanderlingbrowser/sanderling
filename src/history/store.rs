//! Keeps the history in a file. All of this runs on its own thread, because disks can be slow.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use url::Url;

use super::index::{Index, Page, add_ranks, hash, host, rank};
use super::{LINK, TYPED, keepable, now};

/// More pages than this are not kept. Those that are used least go first.
const MOST_PAGES: usize = 100_000;
/// How long to wait for another window that is writing. What cannot be written until then is lost,
/// and closing the browser takes as long, so this is for a disk or computer that is very busy.
const LONGEST_WAIT: Duration = Duration::from_secs(60);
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
            | Self::KeepIcon { .. } => true,
            Self::Reload(_) | Self::Refresh(_) | Self::Import(..) | Self::FindIcons(_) => false,
        }
    }
}

pub enum Answer {
    Loaded(Box<Loaded>),
    /// How many pages an import has added, or what went wrong.
    Imported(Result<usize, String>),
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

pub fn run(path: PathBuf, tasks: Receiver<Task>, answers: Sender<Answer>, wake: impl Fn()) {
    let mut store = match Store::open(&path) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("sanderling: could not open the history: {error}");
            return;
        }
    };
    let answer = |answer: rusqlite::Result<Answer>| match answer {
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

struct Store {
    file: Connection,
    /// Changes when another window of the browser writes.
    version: i64,
}

impl Store {
    fn open(path: &Path) -> rusqlite::Result<Self> {
        let mut store = Self {
            file: Connection::open(path)?,
            version: 0,
        };
        if let Err(error) = store.prepare() {
            let is_damaged = matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
            );
            if !is_damaged {
                return Err(error);
            }
            // Put aside, and not deleted, because it may still be of use to someone.
            drop(store);
            let aside = path.with_extension("damaged.sqlite3");
            eprintln!(
                "sanderling: could not read the history, so it is now in {}: {error}",
                aside.display()
            );
            let _ = std::fs::rename(path, aside);
            store = Self {
                file: Connection::open(path)?,
                version: 0,
            };
            store.prepare()?;
        }
        Ok(store)
    }

    fn prepare(&mut self) -> rusqlite::Result<()> {
        self.file.busy_timeout(LONGEST_WAIT)?;
        // What is deleted is overwritten too.
        self.file.pragma_update(None, "secure_delete", true)?;
        self.file.execute_batch(
            "CREATE TABLE IF NOT EXISTS pages (
                 id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE,
                 title TEXT NOT NULL, about TEXT NOT NULL
             );
             -- The time is in milliseconds since 1970.
             CREATE TABLE IF NOT EXISTS visits (
                 page INTEGER NOT NULL, time INTEGER NOT NULL, weight REAL NOT NULL,
                 PRIMARY KEY (page, time)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS choices (
                 typed TEXT NOT NULL, page INTEGER NOT NULL, time INTEGER NOT NULL,
                 PRIMARY KEY (typed, page, time)
             ) WITHOUT ROWID;
             -- A PNG in base64.
             CREATE TABLE IF NOT EXISTS icons (host TEXT PRIMARY KEY, icon TEXT NOT NULL)
             WITHOUT ROWID;",
        )?;
        self.is_changed_elsewhere();
        Ok(())
    }

    fn is_changed_elsewhere(&mut self) -> bool {
        let version = self
            .file
            .pragma_query_value(None, "data_version", |row| row.get(0));
        let version = version.unwrap_or(self.version);
        std::mem::replace(&mut self.version, version) != version
    }

    /// Reads everything.
    fn load(&mut self, number: u64) -> rusqlite::Result<Answer> {
        let mut ranks: HashMap<i64, (f32, bool)> = HashMap::new();
        let mut query = self.file.prepare("SELECT page, time, weight FROM visits")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let weight: f64 = row.get(2)?;
            let new = rank(row.get(1)?, weight);
            let is_chosen = weight >= TYPED;
            ranks
                .entry(row.get(0)?)
                .and_modify(|(rank, chosen)| {
                    *rank = add_ranks(*rank, new);
                    *chosen |= is_chosen;
                })
                .or_insert((new, is_chosen));
        }
        let mut pages = Vec::with_capacity(ranks.len());
        let mut query = self
            .file
            .prepare("SELECT id, url, title, about FROM pages")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            if let Some((rank, is_chosen)) = ranks.get(&id) {
                let page = Page {
                    url: row.get(1)?,
                    title: row.get(2)?,
                    about: row.get(3)?,
                    rank: *rank,
                    is_chosen: *is_chosen,
                };
                pages.push((id, page));
            }
        }
        drop(ranks);
        drop(rows);
        drop(query);
        if pages.len() > MOST_PAGES {
            pages.sort_by(|(_, a), (_, b)| b.rank.total_cmp(&a.rank));
            let change = begin(&self.file)?;
            for (id, _) in pages.drain(MOST_PAGES..) {
                delete(&change, id)?;
            }
            change.commit()?;
        }

        let mut choices = Choices::default();
        let mut query = self.file.prepare(
            "SELECT typed, url, time FROM choices JOIN pages ON pages.id = choices.page",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let (typed, url) = (row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?);
            choices.add(typed, hash(url), rank(row.get(2)?, 1.0));
        }
        let index = Index::new(pages.into_iter().map(|(_, page)| page).collect());
        Ok(Answer::Loaded(Box::new(Loaded {
            number,
            index,
            choices,
        })))
    }

    fn write_all(&self, tasks: &[Task]) {
        let report = |error| eprintln!("sanderling: could not save the history: {error}");
        match self.write(tasks) {
            // One of them may be at fault, which should not cost the others.
            Err(error)
                if tasks.len() > 1
                    && error.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) =>
            {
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
    fn write(&self, tasks: &[Task]) -> rusqlite::Result<()> {
        let change = begin(&self.file)?;
        for task in tasks {
            apply(&change, task)?;
        }
        change.commit()
    }

    fn icons(&self, hosts: Vec<String>) -> rusqlite::Result<Answer> {
        let mut query = self
            .file
            .prepare("SELECT icon FROM icons WHERE host = ?1")?;
        let mut icons = Vec::new();
        for host in hosts {
            let icon = query.query_row([&host], |row| row.get(0)).optional()?;
            icons.push((host, icon));
        }
        Ok(Answer::Icons(icons))
    }

    /// Adds the visits of another browser, based on Chromium. Doing it twice adds nothing.
    /// Returns how many pages are new.
    fn import(&mut self, folder: &Path) -> rusqlite::Result<usize> {
        let other = open_locked(&folder.join("History"))?;
        let count = |file: &Connection| -> rusqlite::Result<i64> {
            file.query_row("SELECT count(*) FROM pages", [], |row| row.get(0))
        };
        let before = count(&self.file)?;
        let change = begin(&self.file)?;
        let mut ids = HashMap::new();
        let mut query = other.prepare("SELECT id, url, title FROM urls WHERE hidden = 0")?;
        let mut rows = query.query([])?;
        // The best page of each host, for its icon.
        let mut hosts: HashMap<String, String> = HashMap::new();
        while let Some(row) = rows.next()? {
            let url: String = row.get(1)?;
            let Some(url) = Url::parse(&url).ok().and_then(|url| keepable(&url)) else {
                continue;
            };
            let title: Option<String> = row.get(2)?;
            ids.insert(row.get::<_, i64>(0)?, (url, title.unwrap_or_default()));
        }
        let latest = now();
        let mut noted: HashMap<i64, i64> = HashMap::new();
        let mut query = other.prepare("SELECT url, visit_time, transition FROM visits")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let (other_id, time, kind): (i64, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let Some(weight) = weight(kind) else { continue };
            let Some((url, title)) = ids.get(&other_id) else {
                continue;
            };
            let id = match noted.get(&other_id) {
                Some(id) => *id,
                None => {
                    let id = note_page(&change, url, title, "")?;
                    noted.insert(other_id, id);
                    if let Some(host) = host(url) {
                        let shortest = hosts.entry(host.to_owned()).or_insert(url.clone());
                        if url.len() < shortest.len() {
                            *shortest = url.clone();
                        }
                    }
                    id
                }
            };
            // Chromium counts microseconds since 1601.
            let time = time / 1000 - 11_644_473_600_000;
            note_visit(&change, id, time.min(latest), weight)?;
        }
        if let Some(mut icons) = crate::import::Icons::open(&folder.join("Favicons")) {
            for (host, url) in hosts.into_iter().take(MOST_ICONS) {
                if let Some(icon) = icons.of(&url) {
                    change.execute("INSERT OR IGNORE INTO icons VALUES (?1, ?2)", [host, icon])?;
                }
            }
        }
        change.commit()?;
        Ok((count(&self.file)? - before) as usize)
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

/// Opens a file that the other browser keeps locked while it runs. This reads it without waiting,
/// and without leaving anything behind.
fn open_locked(path: &Path) -> rusqlite::Result<Connection> {
    let mut address =
        Url::from_file_path(path).map_err(|()| rusqlite::Error::InvalidPath(path.to_owned()))?;
    address.set_query(Some("immutable=1"));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    Connection::open_with_flags(address.as_str(), flags)
}

/// Starts a change, once no other window is writing. SQLite would otherwise begin by reading, and
/// when two windows then both want to write, one of them fails at once instead of waiting.
fn begin(file: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(file, TransactionBehavior::Immediate)
}

fn apply(change: &Connection, task: &Task) -> rusqlite::Result<()> {
    match task {
        Task::Visit { page, time, weight } => {
            let id = note_page(change, &page.url, &page.title, &page.about)?;
            note_visit(change, id, *time, *weight)?;
        }
        Task::Describe { url, title, about } => describe(change, url, title, about)?,
        Task::Choose { typed, url, time } => {
            if let Some(id) = find(change, url)? {
                change.execute(
                    "INSERT OR IGNORE INTO choices VALUES (?1, ?2, ?3)",
                    params![typed, id, time],
                )?;
            }
        }
        Task::Forget(url) => {
            if let Some(id) = find(change, url)? {
                delete(change, id)?;
            }
            delete_lost_icons(change)?;
        }
        Task::Clear(since) => {
            match since {
                Some(since) => {
                    change.execute("DELETE FROM visits WHERE time >= ?1", [since])?;
                    change.execute("DELETE FROM choices WHERE time >= ?1", [since])?;
                    let lost = "NOT IN (SELECT page FROM visits)";
                    change.execute(&format!("DELETE FROM pages WHERE id {lost}"), [])?;
                    change.execute(&format!("DELETE FROM choices WHERE page {lost}"), [])?;
                }
                None => {
                    for table in ["visits", "choices", "pages"] {
                        change.execute(&format!("DELETE FROM {table}"), [])?;
                    }
                }
            }
            delete_lost_icons(change)?;
        }
        Task::KeepIcon { host, icon } => {
            change.execute("INSERT OR REPLACE INTO icons VALUES (?1, ?2)", [host, icon])?;
        }
        Task::Reload(_) | Task::Refresh(_) | Task::Import(..) | Task::FindIcons(_) => {}
    }
    Ok(())
}

fn find(file: &Connection, url: &str) -> rusqlite::Result<Option<i64>> {
    file.prepare_cached("SELECT id FROM pages WHERE url = ?1")?
        .query_row([url], |row| row.get(0))
        .optional()
}

/// Returns the number of a page, which is new if it was not there.
fn note_page(file: &Connection, url: &str, title: &str, about: &str) -> rusqlite::Result<i64> {
    if let Some(id) = find(file, url)? {
        describe(file, url, title, about)?;
        return Ok(id);
    }
    file.prepare_cached("INSERT INTO pages (url, title, about) VALUES (?1, ?2, ?3)")?
        .insert([url, title, about])
}

fn describe(file: &Connection, url: &str, title: &str, about: &str) -> rusqlite::Result<()> {
    file.prepare_cached(
        "UPDATE pages SET title = iif(?2 = '', title, ?2), about = iif(?3 = '', about, ?3)
         WHERE url = ?1",
    )?
    .execute([url, title, about])?;
    Ok(())
}

fn note_visit(file: &Connection, page: i64, time: i64, weight: f64) -> rusqlite::Result<()> {
    file.prepare_cached("INSERT OR IGNORE INTO visits VALUES (?1, ?2, ?3)")?
        .execute(params![page, time, weight])?;
    Ok(())
}

fn delete(file: &Connection, page: i64) -> rusqlite::Result<()> {
    for query in [
        "DELETE FROM visits WHERE page = ?1",
        "DELETE FROM choices WHERE page = ?1",
        "DELETE FROM pages WHERE id = ?1",
    ] {
        file.prepare_cached(query)?.execute([page])?;
    }
    Ok(())
}

/// An icon tells where the user has been, so it goes with the last page of its host.
fn delete_lost_icons(file: &Connection) -> rusqlite::Result<()> {
    let mut hosts = HashSet::new();
    let mut query = file.prepare("SELECT url FROM pages")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(host) = host(row.get_ref(0)?.as_str()?) {
            hosts.insert(host.to_owned());
        }
    }
    let mut query = file.prepare("SELECT host FROM icons")?;
    let icons = query.query_map([], |row| row.get::<_, String>(0))?;
    let lost: Vec<_> = icons
        .filter_map(Result::ok)
        .filter(|host| !hosts.contains(host))
        .collect();
    for host in lost {
        file.execute("DELETE FROM icons WHERE host = ?1", [host])?;
    }
    Ok(())
}
