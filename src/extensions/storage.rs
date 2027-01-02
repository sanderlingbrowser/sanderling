//! `chrome.storage`: one JSON file for each extension and area.
//!
//! Values stay as JSON text, so that a page's scripts pay for reading only what they ask for.
//! Files are written on another thread, a moment after the last change.
//!
//! Some extensions keep lists of many megabytes, which they need only when they start. Each large
//! value has its own file: it is not in memory, and a change to another value does not write it
//! again.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};

use crate::whole_file;
use sanderling_vault::{is_sealed_file, seal, seals};

/// How long to wait for more changes before writing a file.
const WRITE_DELAY: Duration = Duration::from_millis(200);
/// How long changes can go on before the file is written anyway.
const WRITE_DEADLINE: Duration = Duration::from_secs(2);

/// Values from this size on get their own file.
const LARGE: usize = 64 * 1024;
/// In the area's file, the values that have their own. Extensions cannot use this key.
const FILES_KEY: &str = "\0files";

pub type Items = BTreeMap<String, Box<RawValue>>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    #[serde(skip_serializing_if = "Option::is_none")]
    old_value: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_value: Option<Box<RawValue>>,
}

pub type Changes = BTreeMap<String, Change>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub total_bytes: Option<usize>,
    pub item_bytes: Option<usize>,
    pub items: Option<usize>,
}

pub struct StorageArea {
    shared: Arc<Shared>,
    limits: Limits,
    bytes: usize,
    changed: Option<Sender<()>>,
    writer: Option<JoinHandle<()>>,
}

struct Shared {
    /// None for what is forgotten when the browser closes.
    path: Option<PathBuf>,
    /// Whether the files are encrypted if the system keeps a key.
    is_sealed: bool,
    values: Mutex<BTreeMap<String, Value>>,
}

#[derive(Clone)]
enum Value {
    InMemory(Arc<str>),
    InFile(ValueFile),
}

/// Numbers, because names could lead out of the folder.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct ValueFile {
    number: u64,
    bytes: usize,
}

impl StorageArea {
    /// Fails if there is a file that cannot be read, so that it is never written over.
    pub fn open(path: PathBuf, limits: Limits) -> io::Result<Self> {
        Self::open_with(path, limits, false)
    }

    /// The same for what the extension itself has stored, which can be anything: the files are
    /// encrypted if the system keeps a key.
    pub fn open_sealed(path: PathBuf, limits: Limits) -> io::Result<Self> {
        let is_due = seals() && path.is_file() && !is_sealed_file(&path);
        let mut area = Self::open_with(path, limits, true)?;
        if is_due {
            // From before there was a key.
            area.save_soon();
        }
        Ok(area)
    }

    fn open_with(path: PathBuf, limits: Limits, is_sealed: bool) -> io::Result<Self> {
        let mut items: Items = match sanderling_vault::read(&path) {
            Ok(json) => serde_json::from_slice(&json)?,
            Err(error) if error.kind() == ErrorKind::NotFound => Items::new(),
            Err(error) => return Err(error),
        };
        let files: BTreeMap<String, ValueFile> = match items.remove(FILES_KEY) {
            Some(files) => serde_json::from_str(files.get())?,
            None => BTreeMap::new(),
        };
        let values: BTreeMap<_, _> = items
            .into_iter()
            .map(|(key, value)| (key, Value::InMemory(text(value))))
            .chain(
                files
                    .into_iter()
                    .map(|(key, file)| (key, Value::InFile(file))),
            )
            .collect();
        Ok(Self {
            bytes: values
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum(),
            shared: Arc::new(Shared {
                path: Some(path),
                is_sealed,
                values: Mutex::new(values),
            }),
            limits,
            changed: None,
            writer: None,
        })
    }

    /// An area that is never written to a file.
    pub fn in_memory(limits: Limits) -> Self {
        Self {
            shared: Arc::new(Shared {
                path: None,
                is_sealed: false,
                values: Mutex::default(),
            }),
            limits,
            bytes: 0,
            changed: None,
            writer: None,
        }
    }

    /// A JSON object with everything, if there are no `keys`.
    pub fn get(&self, keys: Option<&[String]>) -> String {
        let values = self.shared.values();
        let found: BTreeMap<&String, &Value> = match keys {
            None => values.iter().collect(),
            Some(keys) => keys
                .iter()
                .filter_map(|key| values.get_key_value(key))
                .collect(),
        };
        let bytes: usize = found
            .iter()
            .map(|(key, value)| key.len() + value.len() + 8)
            .sum();
        // The text can have many megabytes, so it is written only once.
        let mut json = String::with_capacity(bytes + 2);
        json.push('{');
        for (key, value) in found {
            let before = json.len();
            if before > 1 {
                json.push(',');
            }
            json.push_str(&serde_json::Value::from(key.as_str()).to_string());
            json.push(':');
            if let Err(error) = self.shared.read(value, &mut json) {
                eprintln!("sanderling: could not read a stored value: {error}");
                json.truncate(before);
            }
        }
        json.push('}');
        json
    }

    pub fn items(&self) -> Result<Items, String> {
        serde_json::from_str(&self.get(None)).map_err(|error| error.to_string())
    }

    pub fn keys(&self) -> Vec<String> {
        self.shared.values().keys().cloned().collect()
    }

    pub fn bytes_in_use(&self, keys: Option<&[String]>) -> usize {
        let Some(keys) = keys else { return self.bytes };
        let values = self.shared.values();
        keys.iter()
            .filter_map(|key| Some(key.len() + values.get(key)?.len()))
            .sum()
    }

    /// Stores all of the items, or none of them if they do not fit. The changes are complete only if
    /// somebody wants them, because old values may have to be read from their files.
    pub fn set(&mut self, new_items: Items, wanted: bool) -> Result<Changes, &'static str> {
        let mut values = self.shared.values();
        let mut bytes = self.bytes;
        let mut count = values.len();
        for (key, value) in &new_items {
            if key == FILES_KEY {
                return Err("This key cannot be used");
            }
            let new_size = key.len() + value.get().len();
            if self.limits.item_bytes.is_some_and(|limit| new_size > limit) {
                return Err("QUOTA_BYTES_PER_ITEM quota exceeded");
            }
            bytes += new_size;
            match values.get(key) {
                Some(old) => bytes -= key.len() + old.len(),
                None => count += 1,
            }
        }
        if self.limits.total_bytes.is_some_and(|limit| bytes > limit) {
            return Err("QUOTA_BYTES quota exceeded");
        }
        if self.limits.items.is_some_and(|limit| count > limit) {
            return Err("MAX_ITEMS quota exceeded");
        }
        let mut changes = Changes::new();
        let mut has_changed = false;
        for (key, value) in new_items {
            let old = values.get(&key);
            if old.is_some_and(|old| self.shared.is(old, value.get())) {
                continue;
            }
            has_changed = true;
            if wanted {
                let change = Change {
                    old_value: old.and_then(|old| self.shared.raw(old)),
                    new_value: Some(value.clone()),
                };
                changes.insert(key.clone(), change);
            }
            values.insert(key, Value::InMemory(text(value)));
        }
        drop(values);
        self.bytes = bytes;
        if has_changed {
            self.save_soon();
        }
        Ok(changes)
    }

    /// Everything, if there are no `keys`. For `wanted`, see `set`.
    pub fn remove(&mut self, keys: Option<&[String]>, wanted: bool) -> Changes {
        let mut values = self.shared.values();
        let removed: BTreeMap<String, Value> = match keys {
            None => std::mem::take(&mut *values),
            Some(keys) => keys
                .iter()
                .filter_map(|key| values.remove_entry(key))
                .collect(),
        };
        self.bytes -= removed
            .iter()
            .map(|(key, value)| key.len() + value.len())
            .sum::<usize>();
        let has_changed = !removed.is_empty();
        let mut changes = Changes::new();
        if wanted {
            for (key, old) in removed {
                let change = Change {
                    old_value: self.shared.raw(&old),
                    new_value: None,
                };
                changes.insert(key, change);
            }
        }
        drop(values);
        if has_changed {
            self.save_soon();
        }
        changes
    }

    /// The writer starts with the first change. Most extensions rarely make one.
    fn save_soon(&mut self) {
        if self.shared.path.is_none() {
            return;
        }
        let shared = &self.shared;
        let writer = &mut self.writer;
        let changed = self.changed.get_or_insert_with(|| {
            let (sender, receiver) = mpsc::channel();
            let shared = shared.clone();
            *writer = Some(thread::spawn(move || {
                while receiver.recv().is_ok() {
                    let deadline = Instant::now() + WRITE_DEADLINE;
                    while Instant::now() < deadline && receiver.recv_timeout(WRITE_DELAY).is_ok() {}
                    shared.save();
                }
            }));
            sender
        });
        // This fails only if the writer has panicked, which it has then said.
        let _ = changed.send(());
    }
}

impl Drop for StorageArea {
    /// Waits for the last changes to be written.
    fn drop(&mut self) {
        self.changed = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Value {
    fn len(&self) -> usize {
        match self {
            Self::InMemory(json) => json.len(),
            Self::InFile(file) => file.bytes,
        }
    }
}

impl Shared {
    /// The writer deletes files only after it has taken them out of here, so a file that is here can
    /// be read as long as this is locked.
    fn values(&self) -> MutexGuard<'_, BTreeMap<String, Value>> {
        self.values.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Appends the value's JSON.
    fn read(&self, value: &Value, json: &mut String) -> io::Result<()> {
        let file = match value {
            Value::InMemory(value) => {
                json.push_str(value);
                return Ok(());
            }
            Value::InFile(file) => file,
        };
        let path = self
            .path
            .as_deref()
            .ok_or(ErrorKind::NotFound)
            .map(|path| file_path(path, file.number))?;
        let text = String::from_utf8(sanderling_vault::read(&path)?).map_err(io::Error::other)?;
        if text.len() != file.bytes {
            return Err(ErrorKind::InvalidData.into());
        }
        json.push_str(&text);
        Ok(())
    }

    fn raw(&self, value: &Value) -> Option<Box<RawValue>> {
        let mut json = String::with_capacity(value.len());
        self.read(value, &mut json).ok()?;
        RawValue::from_string(json).ok()
    }

    fn is(&self, value: &Value, json: &str) -> bool {
        if value.len() != json.len() {
            return false;
        }
        match value {
            Value::InMemory(value) => **value == *json,
            Value::InFile(_) => self.raw(value).is_some_and(|value| value.get() == json),
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Err(error) = self.try_save(path) {
            eprintln!("sanderling: could not save {}: {error}", path.display());
        }
    }

    fn write(&self, path: &Path, json: &[u8]) -> io::Result<()> {
        if self.is_sealed {
            whole_file::write(path, &seal(json)?)
        } else {
            whole_file::write(path, json)
        }
    }

    /// Encrypts the large values that an earlier version has written.
    fn seal_files(&self, path: &Path) -> io::Result<()> {
        // The area's file is written after them, so they are done if that is.
        if !self.is_sealed || !seals() || is_sealed_file(path) {
            return Ok(());
        }
        let numbers: Vec<_> = self
            .values()
            .values()
            .filter_map(|value| match value {
                Value::InFile(file) => Some(file.number),
                Value::InMemory(_) => None,
            })
            .collect();
        for number in numbers {
            let file = file_path(path, number);
            if !is_sealed_file(&file) && file.is_file() {
                self.write(&file, &whole_file::read(&file)?)?;
            }
        }
        Ok(())
    }

    /// The large values first. Until the area's file names the new ones, the old ones stay.
    fn try_save(&self, path: &Path) -> io::Result<()> {
        self.seal_files(path)?;
        let mut large = Vec::new();
        let mut last_number = 0;
        for (key, value) in &*self.values() {
            match value {
                Value::InMemory(json) if json.len() >= LARGE => {
                    large.push((key.clone(), json.clone()));
                }
                Value::InMemory(_) => {}
                Value::InFile(file) => last_number = last_number.max(file.number),
            }
        }
        let mut written = Vec::new();
        for (number, (key, json)) in (last_number + 1..).zip(large) {
            self.write(&file_path(path, number), json.as_bytes())?;
            written.push((key, json, number));
        }

        let mut files = BTreeMap::new();
        let mut small = BTreeMap::new();
        let mut values = self.values();
        for (key, json, number) in written {
            // Unless it has changed in the meantime.
            if let Some(value) = values.get_mut(&key)
                && matches!(value, Value::InMemory(now) if Arc::ptr_eq(now, &json))
            {
                let bytes = json.len();
                *value = Value::InFile(ValueFile { number, bytes });
            }
        }
        for (key, value) in &*values {
            match value {
                Value::InMemory(json) => {
                    small.insert(key.clone(), json.clone());
                }
                Value::InFile(file) => {
                    files.insert(key.clone(), *file);
                }
            }
        }
        drop(values);

        let mut items = Items::new();
        for (key, json) in small {
            items.insert(key, RawValue::from_string(json.to_string())?);
        }
        if !files.is_empty() {
            items.insert(FILES_KEY.into(), to_raw_value(&files)?);
        }
        self.write(path, &serde_json::to_vec(&items)?)?;
        let used: BTreeSet<PathBuf> = files
            .values()
            .map(|file| file_path(path, file.number))
            .collect();
        delete_others(&files_folder(path), &used)
    }
}

fn text(value: Box<RawValue>) -> Arc<str> {
    Box::<str>::from(value).into()
}

fn files_folder(path: &Path) -> PathBuf {
    path.with_extension("files")
}

fn file_path(path: &Path, number: u64) -> PathBuf {
    files_folder(path).join(format!("{number}.json"))
}

fn delete_others(folder: &Path, used: &BTreeSet<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let path = entry?.path();
        if !used.contains(&path) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(json: &str) -> Items {
        serde_json::from_str(json).unwrap()
    }

    /// In a process of its own, because the key counts for all of it.
    #[test]
    fn encrypted_files() {
        const ALONE: &str = "SANDERLING_TEST_SEALED";
        if std::env::var_os(ALONE).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["extensions::storage::tests::encrypted_files", "--exact"])
                .env(ALONE, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let name = format!("sanderling-sealed-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let path = folder.join("local.json");
        let large = format!(r#""{}""#, "secret ".repeat(LARGE));
        let open = || StorageArea::open_sealed(path.clone(), Limits::default());
        let shows_secret = || {
            let files = files_folder(&path).read_dir().unwrap();
            let files = files.map(|entry| entry.unwrap().path());
            files.chain([path.clone()]).any(|file| {
                let bytes = fs::read(file).unwrap();
                bytes.windows(6).any(|part| part == b"secret")
            })
        };
        let mut area = open().unwrap();
        area.set(items(&format!(r#"{{"a": {large}, "b": "secret"}}"#)), false)
            .unwrap();
        let all = area.get(None);
        drop(area);
        assert!(shows_secret());

        // From now on there is a key. The files change over although nothing is stored.
        sanderling_vault::start_with([7; 32], true);
        let area = open().unwrap();
        assert_eq!(area.get(None), all);
        drop(area);
        assert!(!shows_secret());
        let mut area = open().unwrap();
        assert_eq!(area.get(None), all);
        area.set(items(&format!(r#"{{"c": {large}}}"#)), false)
            .unwrap();
        drop(area);
        assert!(!shows_secret());

        // Nothing is written over while it is locked.
        sanderling_vault::start_locked();
        assert!(open().is_err());
        sanderling_vault::start_with([7; 32], true);
        assert_eq!(open().unwrap().keys(), ["a", "b", "c"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_items_between_runs() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-storage-{}", std::process::id()));
        let path = folder.join("local.json");
        let mut area = StorageArea::open(path.clone(), Limits::default()).unwrap();
        area.set(items(r#"{"a": {"b": [1, 2]}, "c": "d"}"#), false)
            .unwrap();
        area.remove(Some(&["c".into()]), false);
        drop(area);

        let area = StorageArea::open(path.clone(), Limits::default()).unwrap();
        assert_eq!(area.get(None), r#"{"a":{"b": [1, 2]}}"#);
        assert_eq!(area.bytes_in_use(None), 1 + r#"{"b": [1, 2]}"#.len());

        fs::write(&path, "not json").unwrap();
        assert!(StorageArea::open(path, Limits::default()).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_large_values_in_their_own_files() {
        let folder = std::env::temp_dir().join(format!("sanderling-large-{}", std::process::id()));
        let path = folder.join("local.json");
        let files = || fs::read_dir(folder.join("local.files")).unwrap().count();
        let open = || StorageArea::open(path.clone(), Limits::default()).unwrap();
        let large = |letter: &str| items(&format!(r#"{{"a": "{}"}}"#, letter.repeat(LARGE)));
        let first = large("x");

        let mut area = open();
        area.set(first.clone(), false).unwrap();
        area.set(items(r#"{"b": 1}"#), false).unwrap();
        drop(area);
        assert_eq!(files(), 1);
        assert!(fs::metadata(&path).unwrap().len() < 100);

        let mut area = open();
        let expected = format!(r#"{{"a":{},"b":1}}"#, first["a"].get());
        assert_eq!(area.get(None), expected);
        assert_eq!(area.keys(), ["a", "b"]);
        assert_eq!(area.bytes_in_use(None), 1 + LARGE + 2 + 1 + 1);
        assert!(area.set(first.clone(), true).unwrap().is_empty());
        let changes = area.set(large("y"), true).unwrap();
        assert_eq!(
            changes["a"].old_value.as_ref().unwrap().get(),
            first["a"].get()
        );
        drop(area);
        assert_eq!(files(), 1);

        let mut area = open();
        assert!(area.get(Some(&["a".into()])).starts_with(r#"{"a":"yyy"#));
        area.set(items(r#"{"\u0000files": {}}"#), false)
            .unwrap_err();
        area.remove(None, false);
        drop(area);
        assert_eq!(files(), 0);
        assert_eq!(open().get(None), "{}");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stores_all_or_nothing() {
        let limits = Limits {
            total_bytes: Some(10),
            ..Limits::default()
        };
        let path = std::env::temp_dir().join("sanderling-storage-never-written/local.json");
        let mut area = StorageArea::open(path, limits).unwrap();
        assert!(
            area.set(items(r#"{"a": 1, "b": "123456789"}"#), false)
                .is_err()
        );
        assert!(area.keys().is_empty());
        assert_eq!(area.bytes_in_use(None), 0);
    }
}
