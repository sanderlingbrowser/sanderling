//! Moves extensions over from Chrome and Brave, with everything they have saved, so that the user
//! is still signed in and finds all settings. The other browser is only read, and keeps its copy.
//!
//! What `chrome.storage` and other parts of the API keep is in files of our own, so these are
//! written here. The rest, `localStorage` and IndexedDB, belongs to the engine, and only a page of
//! the extension can write that. So a hidden page at the extension's address does it, before the
//! extension itself runs for the first time: `page.js`. What it writes waits in a folder next to
//! the extension's data. As long as that is there, the move is not done, and it starts again if the
//! browser was closed.

mod indexed_db;
mod installed;
mod local_storage;

use std::error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sanderling_store::{leveldb, sqlite};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use servo::{EventLoopWaker, WebView};

use self::indexed_db::{Blob, Content, Database, Record};
use self::installed::Installed;
use super::library::{Place, delete, icon};
use super::storage::{Items, Limits, StorageArea};
use crate::whole_file::write as write_whole;
use super::{Extension, Extensions, library, random_name};

/// In the folder for an extension's data: what its page still has to write.
const FOLDER: &str = "moving";
/// Where the page and its files are, at the extension's address.
pub(super) const PATH: &str = "_sanderling/moving/";
/// How long the page can say nothing before something must be wrong.
const PATIENCE: Duration = Duration::from_secs(90);
/// Records go to files of about this size.
const PART: usize = 4 << 20;
/// Of an extension's program, in files. No honest one has as many.
const MOST_FILES: usize = 50_000;
const DEEPEST_FOLDER: usize = 40;

#[derive(Debug)]
enum Error {
    Io(io::Error),
    Damaged(String),
}

impl fmt::Display for Error {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) if is_locked(error) => {
                to.write_str("The other browser is using its files. Close it and try again.")
            }
            Self::Io(error) => write!(to, "A file could not be read or written: {error}"),
            Self::Damaged(what) => write!(to, "Its saved data could not be read: {what}"),
        }
    }
}

/// Whether another program keeps the file to itself, which only happens on Windows.
fn is_locked(error: &io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(SHARING_VIOLATION | LOCK_VIOLATION)
        )
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<leveldb::Error> for Error {
    fn from(error: leveldb::Error) -> Self {
        match error {
            leveldb::Error::Io(error) => Self::Io(error),
            other => Self::Damaged(other.to_string()),
        }
    }
}

impl From<sqlite::Error> for Error {
    fn from(error: sqlite::Error) -> Self {
        match error {
            sqlite::Error::Io(error) => Self::Io(error),
            other => Self::Damaged(other.to_string()),
        }
    }
}

impl From<Box<dyn error::Error>> for Error {
    fn from(error: Box<dyn error::Error>) -> Self {
        Self::Damaged(error.to_string())
    }
}

/// Null if there is no such file.
fn read_json(path: &Path) -> Result<Value, Error> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| Error::Damaged(format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error.into()),
    }
}

/// Reads another browser's files. It can go to another thread, because that takes a while.
#[derive(Clone)]
pub struct Mover {
    folder: PathBuf,
    language: String,
}

/// An extension in another browser, for the page that shows them.
#[derive(Clone, Serialize)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub version: String,
    /// As a `data:` address.
    pub icon: Option<String>,
    /// What the user should know about it, in sentences.
    pub notes: Vec<String>,
    /// Whether it can be moved.
    pub can_move: bool,
}

/// An extension with its data, in files that wait to be put into place. Dropping it deletes them.
pub struct Prepared {
    extension: Extension,
    is_signed: bool,
    is_on: bool,
    program: Folder,
    data: Folder,
}

/// A folder among the programs, deleted when it is dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(folder: &Path) -> Result<Self, Error> {
        let folder = Self(folder.join(library::PROGRAMS).join(random_name()?));
        fs::create_dir_all(&folder.0)?;
        Ok(folder)
    }

    /// Its name, for a list that takes care of it from now on.
    fn keep(mut self) -> String {
        let path = std::mem::take(&mut self.0);
        let name = path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

impl Mover {
    /// The extensions in a profile of the other browser, by name.
    pub fn list(&self, profile: &Path) -> Result<Vec<Found>, String> {
        let installed = installed::find(profile).map_err(|error| error.to_string())?;
        let found = installed.iter().filter_map(|it| self.describe(it));
        let mut found: Vec<_> = found.collect();
        found.sort_by_cached_key(|found| found.name.to_lowercase());
        Ok(found)
    }

    /// None for what is no extension, such as a theme.
    fn describe(&self, installed: &Installed) -> Option<Found> {
        let id = installed.id.clone();
        let loaded = Extension::load_program(&installed.folder, Some(id.clone()), &self.language);
        let extension = match loaded {
            Ok(extension) => extension,
            Err(error) => {
                let manifest = read_json(&installed.folder.join("manifest.json")).ok()?;
                let name = manifest["name"]
                    .as_str()
                    .filter(|name| !name.starts_with("__MSG_"));
                return Some(Found {
                    name: library::short_name(name.unwrap_or(&id)),
                    id,
                    version: String::new(),
                    icon: None,
                    notes: vec![format!("It does not work here: {error}.")],
                    can_move: false,
                });
            }
        };
        if ["theme", "app"]
            .iter()
            .any(|key| extension.manifest.get(key).is_some())
        {
            return None;
        }
        let mut notes = Vec::new();
        if installed.is_malware {
            notes.push("The other browser has blocked it because it is harmful.".to_owned());
        } else if installed.is_too_old {
            notes.push("The other browser does not run it any more. It works here.".to_owned());
        } else if installed.is_off_by_user {
            notes.push("It is switched off there, and stays off here.".to_owned());
        } else if !installed.is_on {
            notes.push("The other browser has switched it off.".to_owned());
        }
        if installed.is_limited {
            notes.push(
                "It may only use some sites there. Here it can use all that it asks for."
                    .to_owned(),
            );
        }
        if !extension.unsupported.is_empty() {
            notes.push(format!(
                "Will not work here yet: {}.",
                extension.missing_parts()
            ));
        }
        Some(Found {
            id,
            name: library::short_name(&extension.name),
            version: extension.version.clone(),
            icon: extension.icon.as_deref().and_then(icon),
            notes,
            can_move: !installed.is_malware,
        })
    }

    /// Copies an extension and what it has saved, for [`Extensions::begin_move`].
    pub fn prepare(&self, profile: &Path, id: &str) -> Result<Prepared, String> {
        self.try_prepare(profile, id)
            .map_err(|error| error.to_string())
    }

    fn try_prepare(&self, profile: &Path, id: &str) -> Result<Prepared, Error> {
        let installed = installed::find(profile)?.into_iter().find(|it| it.id == id);
        let installed = installed
            .filter(|it| !it.is_malware)
            .ok_or_else(|| Error::Damaged("the extension is not there any more".into()))?;
        let program = Folder::new(&self.folder)?;
        copy_program(&installed.folder, &program.0, 0, &mut 0)?;
        let extension = Extension::load_program(&program.0, Some(id.to_owned()), &self.language)?;

        let data = Folder::new(&self.folder)?;
        let limits = Limits::default();
        for (from, to) in [
            ("Local Extension Settings", "local.json"),
            ("Sync Extension Settings", "sync.json"),
        ] {
            let items = leveldb::read(&profile.join(from).join(id))?;
            let items: Items = items
                .into_iter()
                .filter_map(|(key, value)| {
                    let value = RawValue::from_string(String::from_utf8(value).ok()?).ok()?;
                    Some((String::from_utf8(key).ok()?, value))
                })
                .collect();
            if !items.is_empty() {
                let mut area = StorageArea::open(data.0.join(to), limits)?;
                (area.set(items, false)).map_err(|error| Error::Damaged(error.into()))?;
            }
        }
        let save = |name: &str, value: &Value| {
            write_whole(&data.0.join(name), value.to_string().as_bytes())
        };
        // Only what it may ask for counts, see `set_granted_access`.
        extension.set_granted_access(installed.access.clone());
        let access = extension.granted_access();
        if !access.is_empty() {
            save("permissions.json", &json!(access))?;
        }
        if let Some(rules) = installed.rules(profile, &extension)? {
            save("rules.json", &rules)?;
        }
        // See `Session::installed`.
        save("background.json", &json!({ "moved": true }))?;

        let pairs = local_storage::read(profile, id)?;
        let databases = indexed_db::read(profile, id)?;
        if !pairs.is_empty() || !databases.is_empty() {
            write_parts(&data.0.join(FOLDER), &pairs, databases)?;
        }
        Ok(Prepared {
            extension,
            is_signed: installed.is_signed,
            is_on: !installed.is_off_by_user,
            program,
            data,
        })
    }
}

fn copy_program(from: &Path, to: &Path, depth: usize, count: &mut usize) -> Result<(), Error> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        *count += 1;
        if *count > MOST_FILES || depth > DEEPEST_FOLDER {
            return Err(Error::Damaged("the extension has too many files".into()));
        }
        // The other browser's own notes about the files.
        if depth == 0 && entry.file_name() == "_metadata" {
            continue;
        }
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            fs::create_dir(&to)?;
            copy_program(&entry.path(), &to, depth + 1, count)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)?;
        }
        // Links could lead anywhere.
    }
    Ok(())
}

/// Writes what `page.js` reads: `list.json`, files with records and files with blobs.
fn write_parts(folder: &Path, pairs: &[String], databases: Vec<Database>) -> Result<(), Error> {
    fs::create_dir_all(folder)?;
    let mut last = 0;
    let mut next = || {
        last += 1;
        last.to_string()
    };
    let mut lists = Vec::new();
    for mut database in databases {
        let mut files = Vec::new();
        for store in &mut database.stores {
            let mut names = Vec::new();
            let mut part = Vec::new();
            let mut records = std::mem::take(&mut store.records).into_iter().peekable();
            while let Some(record) = records.next() {
                write_record(&mut part, record, folder, &mut next)?;
                if part.len() >= PART || records.peek().is_none() {
                    names.push(next());
                    fs::write(folder.join(&names[names.len() - 1]), &part)?;
                    part.clear();
                }
            }
            files.push(names);
        }
        lists.push(database.describe(&files));
    }
    let (pairs, lists) = (indexed_db::list(pairs), indexed_db::list(&lists));
    let list = format!(r#"{{"localStorage":{pairs},"databases":{lists}}}"#);
    write_whole(&folder.join("list.json"), list.as_bytes())?;
    Ok(())
}

/// The key, the value and the list of blobs, each after its length.
fn write_record(
    part: &mut Vec<u8>,
    record: Record,
    folder: &Path,
    next: &mut impl FnMut() -> String,
) -> Result<(), Error> {
    let mut blobs = Vec::new();
    for Blob {
        kind,
        file,
        content,
    } in record.blobs
    {
        let name = next();
        let path = folder.join(&name);
        let is_there = match content {
            Content::Nothing => false,
            Content::Bytes(bytes) => fs::write(path, bytes).map(|()| true)?,
            Content::File(from) => match fs::copy(from, path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                copied => copied.map(|_| true)?,
            },
        };
        if !is_there {
            // `page.js` leaves the record out and says so.
            blobs.push("null".to_owned());
            continue;
        }
        let file = match file {
            Some((name, time)) => format!(r#","name":{name},"time":{time}"#),
            None => String::new(),
        };
        blobs.push(format!(r#"{{"from":"{name}","type":{kind}{file}}}"#));
    }
    let blobs = indexed_db::list(&blobs);
    for bytes in [record.key.as_bytes(), &record.value, blobs.as_bytes()] {
        let length = u32::try_from(bytes.len());
        let length = length.map_err(|_| Error::Damaged("a value is too large".into()))?;
        part.extend(length.to_le_bytes());
        part.extend(bytes);
    }
    Ok(())
}

/// What the network's threads serve to the page of a move, and what it has said.
pub(super) struct Page {
    folder: PathBuf,
    waker: Option<Arc<dyn EventLoopWaker>>,
    said: Mutex<Said>,
}

struct Said {
    last: Instant,
    /// `{"skipped": 3}` or `{"error": "..."}`.
    result: Option<Value>,
}

impl Page {
    /// Answers a request for a file below [`PATH`], with its type.
    pub(super) fn read(&self, name: &str, query: &str) -> Option<(Vec<u8>, &'static str)> {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        said.last = Instant::now();
        match name {
            "page.html" => Some((
                b"<!DOCTYPE html><script src=\"page.js\"></script>".into(),
                "text/html; charset=utf-8",
            )),
            "page.js" => Some((
                include_str!("page.js").into(),
                "text/javascript; charset=utf-8",
            )),
            "alive" => Some((Vec::new(), "text/plain")),
            "done" => {
                let unknown = || json!({ "error": "unknown" });
                said.result = Some(serde_json::from_str(query).unwrap_or_else(|_| unknown()));
                if let Some(waker) = &self.waker {
                    waker.wake();
                }
                Some((Vec::new(), "text/plain"))
            }
            name if name == "list.json" || name.bytes().all(|b| b.is_ascii_digit()) => {
                let bytes = fs::read(self.folder.join(name)).ok()?;
                Some((bytes, "application/octet-stream"))
            }
            _ => None,
        }
    }
}

/// A move whose page is at work.
pub(super) struct Move {
    id: String,
    page: Arc<Page>,
    /// Its page closes when this is dropped.
    _webview: WebView,
}

/// A move that has ended: how many saved items had to stay behind, or why it failed.
pub struct Moved {
    pub id: String,
    pub result: Result<u64, String>,
}

impl Extensions {
    pub fn mover(&self) -> Mover {
        Mover {
            folder: self.storage_folder.clone(),
            language: self.language.clone(),
        }
    }

    /// Whether the user has this one, on or off.
    pub fn is_there(&self, id: &str) -> bool {
        self.get(id).is_some() || self.library.borrow().has(id)
    }

    /// Puts an extension and its data into place, instead of any that is there. `from` is the name
    /// of the other browser, and `forget` as in [`Extensions::remove`]. The end of it comes from
    /// [`Extensions::take_moved`].
    pub fn begin_move(
        &self,
        prepared: Prepared,
        from: &str,
        forget: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        let Prepared {
            extension,
            is_signed,
            is_on,
            program,
            data,
        } = prepared;
        let id = &extension.id;
        if self.is_there(id) {
            self.remove(id, forget)?;
        }
        self.forget_removed(forget);
        let place = self.storage_folder.join(id);
        delete(&place)?;
        // If the browser is closed halfway, the data goes at the next start.
        self.set_leftover(id)?;
        fs::rename(&data.0, &place)
            .map_err(|error| format!("Its saved data could not be put into place: {error}"))?;
        data.keep();
        let record = Place::Program {
            folder: program.keep(),
            is_signed,
            from: Some(from.to_owned()),
            is_from_store: false,
        };
        self.set_record(id, record, is_on)?;
        self.changes.set(self.changes.get() + 1);
        if self.is_unfinished(id) {
            self.open_moving_page(id);
        } else {
            self.finish_move(id, Ok(0));
        }
        Ok(())
    }

    /// Whether the extension waits for its data.
    pub(super) fn is_unfinished(&self, id: &str) -> bool {
        self.storage_folder.join(id).join(FOLDER).exists()
    }

    /// The moves that have ended since the last call. The user has to know, and one that has failed
    /// has to be removed again.
    pub fn take_moved(&self) -> Vec<Moved> {
        self.moved.take()
    }

    pub(super) fn open_moving_page(&self, id: &str) {
        let page = Arc::new(Page {
            folder: self.storage_folder.join(id).join(FOLDER),
            waker: self.waker.borrow().clone(),
            said: Mutex::new(Said {
                last: Instant::now(),
                result: None,
            }),
        });
        self.served.set_moving(id, Some(page.clone()));
        let url = url::Url::parse(&format!("{}://{id}/{PATH}page.html", super::SCHEME));
        let webview = url.ok().and_then(|url| self.open_hidden(url));
        // Without one the browser is closing, and the next start goes on.
        if let Some(webview) = webview {
            self.moves.borrow_mut().push(Move {
                id: id.to_owned(),
                page,
                _webview: webview,
            });
        }
    }

    pub(super) fn stop_moving(&self, id: &str) {
        self.served.set_moving(id, None);
        self.moves.borrow_mut().retain(|it| it.id != id);
    }

    /// Ends the moves whose pages are done, and returns when to look again.
    pub(super) fn look_at_moves(&self, now: Instant) -> Option<Instant> {
        let mut ended = Vec::new();
        let mut next = None;
        for it in self.moves.borrow().iter() {
            let said = it.page.said.lock().unwrap_or_else(PoisonError::into_inner);
            let result = match &said.result {
                Some(result) => match result["skipped"].as_u64() {
                    Some(skipped) => Ok(skipped),
                    None => Err(result["error"].as_str().unwrap_or("unknown").to_owned()),
                },
                None if said.last + PATIENCE <= now => Err("it took too long".into()),
                None => {
                    next = next.into_iter().chain([said.last + PATIENCE]).min();
                    continue;
                }
            };
            ended.push((it.id.clone(), result));
        }
        for (id, result) in ended {
            self.stop_moving(&id);
            let result = result.map_err(|error| {
                format!("What it has saved could not be brought over: {error}. Nothing was changed there.")
            });
            self.finish_move(&id, result);
        }
        next
    }

    fn finish_move(&self, id: &str, result: Result<u64, String>) {
        let result = result.and_then(|skipped| {
            delete(&self.storage_folder.join(id).join(FOLDER))?;
            self.run_if_on(id)?;
            Ok(skipped)
        });
        let id = id.to_owned();
        self.moved.borrow_mut().push(Moved { id, result });
    }
}
