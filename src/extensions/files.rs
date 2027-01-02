//! `webkitRequestFileSystem`: files that the pages of an extension keep for themselves, as
//! recorders do with their films. Only such pages have it, and only for the extension's own files.
//!
//! No name that an extension chooses reaches the disk. An index says which numbered parts a file is
//! made of, so that one can grow without being written again. Everything is encrypted if the
//! system keeps a key.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io, thread};

use http::header;
use ipc_channel::ipc;
use net_traits::request::{BodyChunkRequest, BodyChunkResponse, Destination};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use servo::ServoUrl;
use servo::protocol_handler::{Request, ResourceFetchTiming, Response, ResponseBody};
use tokio::sync::oneshot;
use url::Url;

use super::protocol::SCHEME;
use crate::whole_file;

/// `filesystem:chrome-extension://…/persistent/a.webm` is the file `a.webm`.
pub const FILES_SCHEME: &str = "filesystem";

/// In the folder of the extension's data.
const FOLDER: &str = "files";
const INDEX: &str = "index";
const PERSISTENT: &str = "persistent";
/// Is empty after each start of the browser.
const TEMPORARY: &str = "temporary";

/// The most in one part, and so in memory while something is written.
const PART: usize = 4 << 20;
/// What arrives is added to the last part while that is smaller.
const SMALL: u64 = 256 << 10;
/// For all files of an extension.
const MOST_BYTES: u64 = 8 << 30;
const MOST_ENTRIES: usize = 10_000;
const LONGEST_PATH: usize = 1024;
/// How long to wait for the page that sends something.
const PATIENCE: Duration = Duration::from_secs(30);

/// The name of a `DOMException`, and what it says.
type Failure = (&'static str, String);

fn failure(name: &'static str, text: &str) -> Failure {
    (name, text.to_owned())
}

fn not_found() -> Failure {
    failure(
        "NotFoundError",
        "A requested file or directory could not be found.",
    )
}

fn of_disk(error: &io::Error) -> Failure {
    (
        "InvalidStateError",
        format!("The file could not be used: {error}"),
    )
}

/// What `api.js` asks for in the address.
#[derive(Deserialize)]
struct Wish {
    #[serde(rename = "do")]
    name: String,
    path: String,
    #[serde(default)]
    create: bool,
    #[serde(default)]
    exclusive: bool,
    #[serde(default)]
    directory: bool,
    #[serde(default)]
    recursive: bool,
    /// Where to write, or the new length.
    #[serde(default)]
    position: u64,
    /// For moving and copying.
    #[serde(default)]
    to: String,
}

/// The files of all extensions.
#[derive(Clone, Default)]
pub struct Files {
    /// Of all extensions' data.
    folder: PathBuf,
    open: Arc<Mutex<HashMap<String, Arc<Mutex<Store>>>>>,
}

impl Files {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            open: Arc::default(),
        }
    }

    /// Call this when the extension is gone, or before its data is.
    pub fn forget(&self, id: &str) {
        lock(&self.open).remove(id);
    }

    fn store(&self, id: &str) -> io::Result<Arc<Mutex<Store>>> {
        let mut open = lock(&self.open);
        if let Some(store) = open.get(id) {
            return Ok(store.clone());
        }
        let store = Arc::new(Mutex::new(Store::open(self.folder.join(id).join(FOLDER))?));
        open.insert(id.to_owned(), store.clone());
        Ok(store)
    }

    /// Carries out what a page of the extension asks for. The caller has checked that it is one.
    pub async fn answer(
        &self,
        id: &str,
        wish: String,
        request: &Request,
        url: ServoUrl,
    ) -> Response {
        let (files, id, sent) = (self.clone(), id.to_owned(), request.clone());
        let answer = on_a_thread(move || {
            let wish: Wish = serde_json::from_str(&wish)
                .map_err(|error| failure("SyntaxError", &error.to_string()))?;
            let store = files.store(&id).map_err(|error| of_disk(&error))?;
            match wish.name.as_str() {
                "read" => {
                    let store = lock(&store);
                    let size = store.size(&wish.path)?;
                    Ok(Answer::Bytes(store.read(&wish.path, 0..size)?))
                }
                "write" => write_body(&store, &wish, &sent),
                _ => lock(&store).change(&wish).map(Answer::Value),
            }
        });
        let answer = answer
            .await
            .unwrap_or_else(|| Err(failure("AbortError", "It was stopped.")));
        let response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        let (kind, bytes) = match answer {
            Ok(Answer::Bytes(bytes)) => ("bytes", bytes),
            Ok(Answer::Value(value)) => ("value", json!({ "value": value }).to_string().into()),
            Err((name, text)) => (
                "error",
                json!({ "name": name, "text": text }).to_string().into(),
            ),
        };
        let mut response = response;
        response
            .headers
            .insert("x-kind", http::HeaderValue::from_static(kind));
        *response.body.lock() = ResponseBody::Done(bytes);
        response
    }

    /// What an address with [`FILES_SCHEME`] has. None if there is no such file, or this request
    /// may not have it.
    pub async fn serve(&self, request: &Request, url: ServoUrl) -> Option<Response> {
        let (id, path) = place_of(url.as_url())?;
        if !super::protocol::is_from_extension(request, &id) || is_run(request.destination) {
            return None;
        }
        let wanted = request
            .headers
            .get(header::RANGE)
            .map(|range| range.to_str().unwrap_or_default().to_owned());
        let (files, name) = (self.clone(), path.clone());
        let read = on_a_thread(move || {
            let store = files.store(&id).map_err(|error| of_disk(&error))?;
            let store = lock(&store);
            let size = store.size(&name)?;
            let part = wanted.and_then(|wanted| range(&wanted, size));
            let bytes = store.read(&name, part.clone().unwrap_or(0..size))?;
            Ok::<_, Failure>((bytes, part, size))
        });
        let (bytes, part, size) = read.await?.ok()?;
        let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        let mut set = |name, value: String| {
            if let Ok(value) = value.parse() {
                response.headers.insert(name, value);
            }
        };
        set(
            header::CONTENT_TYPE,
            mime_guess::from_path(&path)
                .first_or_octet_stream()
                .to_string(),
        );
        set(header::CONTENT_LENGTH, bytes.len().to_string());
        set(header::ACCEPT_RANGES, "bytes".into());
        if let Some(part) = &part {
            let last = part.end.saturating_sub(1);
            set(
                header::CONTENT_RANGE,
                format!("bytes {}-{last}/{size}", part.start),
            );
            response.status = http::StatusCode::PARTIAL_CONTENT.into();
        }
        *response.body.lock() = ResponseBody::Done(bytes);
        Some(response)
    }
}

/// Whether the extension with this address owns the file at that one.
pub(super) fn owns(own: &ServoUrl, file: &ServoUrl) -> bool {
    own.scheme() == SCHEME
        && place_of(file.as_url()).is_some_and(|(id, _)| own.host_str() == Some(&id))
}

/// The extension, and the path that the index knows.
fn place_of(url: &Url) -> Option<(String, String)> {
    let inner = Url::parse(url.as_str().strip_prefix(FILES_SCHEME)?.strip_prefix(':')?).ok()?;
    if inner.scheme() != SCHEME {
        return None;
    }
    let path = percent_decode_str(inner.path()).decode_utf8().ok()?;
    let path = path.strip_prefix('/')?.to_owned();
    Some((inner.host_str()?.to_owned(), path))
}

/// Pages and scripts come from the extension's package only.
fn is_run(destination: Destination) -> bool {
    !matches!(
        destination,
        Destination::None
            | Destination::Audio
            | Destination::Video
            | Destination::Image
            | Destination::Track
    )
}

/// `bytes=3-` or `bytes=3-9`.
fn range(text: &str, size: u64) -> Option<Range<u64>> {
    let (first, last) = text.trim().strip_prefix("bytes=")?.split_once('-')?;
    let first = first.trim().parse().ok().filter(|first| *first < size)?;
    let end = match last.trim() {
        "" => size,
        last => last.parse::<u64>().ok()?.saturating_add(1).min(size),
    };
    (first < end).then_some(first..end)
}

enum Answer {
    Bytes(Vec<u8>),
    Value(Value),
}

/// The disk can be slow, and nothing else is to wait for it.
async fn on_a_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (sender, receiver) = oneshot::channel();
    let started = thread::Builder::new()
        .name("ExtensionFiles".into())
        .spawn(move || {
            let _ = sender.send(work());
        });
    started.ok()?;
    receiver.await.ok()
}

/// Writes what the page sends, as it arrives.
fn write_body(store: &Mutex<Store>, wish: &Wish, request: &Request) -> Result<Answer, Failure> {
    let stopped = || failure("AbortError", "The page has stopped sending.");
    let mut position = wish.position;
    let mut write = |bytes: &mut Vec<u8>| {
        let mut store = lock(store);
        store.write(&wish.path, position, bytes)?;
        position += bytes.len() as u64;
        bytes.clear();
        Ok::<_, Failure>(())
    };
    let mut waiting = Vec::new();
    if let Some(body) = &request.body {
        let page = body.clone_stream();
        let (sender, receiver) = ipc::channel().map_err(|_| stopped())?;
        let ask = |message| match &*page.lock() {
            Some(page) => page.send(message).map_err(|_| stopped()),
            None => Err(stopped()),
        };
        ask(BodyChunkRequest::Connect(sender))?;
        loop {
            ask(BodyChunkRequest::Chunk)?;
            match receiver.try_recv_timeout(PATIENCE).map_err(|_| stopped())? {
                BodyChunkResponse::Chunk(bytes) => {
                    for bytes in bytes.chunks(PART) {
                        if waiting.len() + bytes.len() > PART {
                            write(&mut waiting)?;
                        }
                        waiting.extend_from_slice(bytes);
                    }
                }
                BodyChunkResponse::Done => break,
                BodyChunkResponse::Error => return Err(stopped()),
            }
        }
    }
    write(&mut waiting)?;
    Ok(Answer::Value(
        json!({ "size": lock(store).size(&wish.path)? }),
    ))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The files of one extension.
struct Store {
    folder: PathBuf,
    index: Index,
}

#[derive(Default, Deserialize, Serialize)]
struct Index {
    /// The number for the next part.
    next: u64,
    /// By path, such as `persistent/films/a.webm`.
    entries: BTreeMap<String, Entry>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Entry {
    /// In milliseconds since 1970.
    modified: u64,
    /// None for a folder. The numbers of the parts, and how long each is.
    parts: Option<Vec<(u64, u64)>>,
}

impl Entry {
    fn new(is_folder: bool) -> Self {
        Self {
            modified: now(),
            parts: (!is_folder).then(Vec::new),
        }
    }

    fn size(&self) -> u64 {
        self.parts.iter().flatten().map(|(_, size)| size).sum()
    }

    fn describe(&self, path: &str) -> Value {
        json!({
            "path": path, "directory": self.parts.is_none(),
            "size": self.size(), "modified": self.modified,
        })
    }
}

fn now() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    since.as_millis() as u64
}

impl Store {
    fn open(folder: PathBuf) -> io::Result<Self> {
        let index = match sanderling_vault::read(&folder.join(INDEX)) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Index::default(),
            Err(error) => return Err(error),
        };
        let mut store = Self { folder, index };
        store
            .index
            .entries
            .retain(|path, _| is_in(path, PERSISTENT));
        for root in [PERSISTENT, TEMPORARY] {
            let root = store.index.entries.entry(root.to_owned());
            root.or_insert_with(|| Entry::new(true));
        }
        // What was temporary, or was not finished when the browser ended.
        let used: HashSet<_> = store
            .index
            .entries
            .values()
            .flat_map(|entry| &entry.parts)
            .flatten()
            .map(|(number, _)| number.to_string())
            .chain([INDEX.to_owned()])
            .collect();
        for file in store.folder.read_dir().into_iter().flatten().flatten() {
            if !file
                .file_name()
                .to_str()
                .is_some_and(|name| used.contains(name))
            {
                let _ = fs::remove_file(file.path());
            }
        }
        Ok(store)
    }

    fn save(&self) -> Result<(), Failure> {
        let bytes = serde_json::to_vec(&self.index).map_err(io::Error::from);
        bytes
            .and_then(|bytes| self.save_file(INDEX, &bytes))
            .map_err(|error| of_disk(&error))
    }

    fn save_file(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        whole_file::write(&self.folder.join(name), &sanderling_vault::seal(bytes)?)
    }

    fn part(&self, number: u64) -> PathBuf {
        self.folder.join(number.to_string())
    }

    fn delete_parts(&self, parts: impl IntoIterator<Item = (u64, u64)>) {
        for (number, _) in parts {
            // If this fails, it goes at the next start.
            let _ = fs::remove_file(self.part(number));
        }
    }

    fn entry(&self, path: &str) -> Result<&Entry, Failure> {
        self.index.entries.get(path).ok_or_else(not_found)
    }

    fn parts(&self, path: &str) -> Result<&Vec<(u64, u64)>, Failure> {
        let parts = self.entry(path)?.parts.as_ref();
        parts.ok_or_else(|| failure("TypeMismatchError", "The path is a directory."))
    }

    fn size(&self, path: &str) -> Result<u64, Failure> {
        self.parts(path)?;
        Ok(self.entry(path)?.size())
    }

    fn read_part(&self, (number, size): (u64, u64)) -> Result<Vec<u8>, Failure> {
        let bytes = sanderling_vault::read(&self.part(number)).map_err(|error| of_disk(&error))?;
        if bytes.len() as u64 != size {
            return Err(failure("InvalidStateError", "The file is damaged."));
        }
        Ok(bytes)
    }

    fn read(&self, path: &str, wanted: Range<u64>) -> Result<Vec<u8>, Failure> {
        let mut all = Vec::new();
        let mut start = 0;
        for part in self.parts(path)? {
            let end = start + part.1;
            if start < wanted.end && wanted.start < end {
                let bytes = self.read_part(*part)?;
                let from = wanted.start.saturating_sub(start) as usize;
                let to = (wanted.end.min(end) - start) as usize;
                all.extend_from_slice(&bytes[from..to]);
            }
            start = end;
        }
        Ok(all)
    }

    fn add_part(&mut self, bytes: &[u8]) -> Result<(u64, u64), Failure> {
        let number = self.index.next;
        self.index.next += 1;
        self.save_file(&number.to_string(), bytes)
            .map_err(|error| of_disk(&error))?;
        Ok((number, bytes.len() as u64))
    }

    /// Not beyond the end.
    fn write(&mut self, path: &str, position: u64, bytes: &[u8]) -> Result<(), Failure> {
        let size = self.size(path)?;
        if position > size {
            return Err(failure(
                "InvalidStateError",
                "The position is beyond the end of the file.",
            ));
        }
        let total: u64 = self.index.entries.values().map(Entry::size).sum();
        let added = (position + bytes.len() as u64).saturating_sub(size);
        if total + added > MOST_BYTES {
            return Err(failure(
                "QuotaExceededError",
                "The extension has too many files.",
            ));
        }
        let end = position + bytes.len() as u64;
        let (mut parts, mut old, mut start) = (Vec::new(), Vec::new(), 0);
        let before = self.parts(path)?.clone();
        for (index, part) in before.iter().enumerate() {
            let part_end = start + part.1;
            let is_changed = position < part_end && start < end;
            let is_grown =
                index + 1 == before.len() && end > part_end && part.1 < SMALL && position >= start;
            if is_changed || is_grown {
                let mut content = self.read_part(*part)?;
                let from = position.max(start);
                let to = if is_grown { end } else { end.min(part_end) };
                let new = &bytes[(from - position) as usize..(to - position) as usize];
                let at = (from - start) as usize;
                content.truncate(if is_grown { at } else { content.len() });
                if is_grown {
                    content.extend_from_slice(new);
                } else {
                    content[at..at + new.len()].copy_from_slice(new);
                }
                parts.push(self.add_part(&content)?);
                old.push(*part);
                start = if is_grown { end } else { part_end };
            } else {
                parts.push(*part);
                start = part_end;
            }
        }
        if end > start {
            let rest = &bytes[(start.max(position) - position) as usize..];
            for piece in rest.chunks(PART) {
                parts.push(self.add_part(piece)?);
            }
        }
        self.put_parts(path, parts, old)
    }

    fn put_parts(
        &mut self,
        path: &str,
        parts: Vec<(u64, u64)>,
        old: Vec<(u64, u64)>,
    ) -> Result<(), Failure> {
        if let Some(entry) = self.index.entries.get_mut(path) {
            *entry = Entry {
                modified: now(),
                parts: Some(parts),
            };
        }
        self.save()?;
        self.delete_parts(old);
        Ok(())
    }

    fn cut(&mut self, path: &str, length: u64) -> Result<(), Failure> {
        let mut size = self.size(path)?;
        while size < length {
            let zeros = vec![0; (length - size).min(PART as u64) as usize];
            self.write(path, size, &zeros)?;
            size += zeros.len() as u64;
        }
        let (mut parts, mut old, mut start) = (Vec::new(), Vec::new(), 0);
        for part in self.parts(path)?.clone() {
            let end = start + part.1;
            if end <= length {
                parts.push(part);
            } else {
                if start < length {
                    let content = self.read_part(part)?;
                    parts.push(self.add_part(&content[..(length - start) as usize])?);
                }
                old.push(part);
            }
            start = end;
        }
        self.put_parts(path, parts, old)
    }

    /// The names of what is right in this folder.
    fn within(&self, folder: &str) -> impl Iterator<Item = (&String, &Entry)> {
        let start = folder.len() + 1;
        let all = self
            .index
            .entries
            .iter()
            .filter(move |(path, _)| path.len() > start);
        all.filter(move |(path, _)| is_in(path, folder) && !path[start..].contains('/'))
    }

    /// Where something new can go.
    fn check_place(&self, path: &str) -> Result<(), Failure> {
        let (folder, name) = path.rsplit_once('/').ok_or_else(not_found)?;
        let is_name = !matches!(name, "" | "." | "..") && !name.contains(['\\', '\0']);
        if !is_name || path.len() > LONGEST_PATH {
            return Err(failure(
                "InvalidModificationError",
                "The name is not allowed.",
            ));
        }
        if self.entry(folder)?.parts.is_some() {
            return Err(failure("TypeMismatchError", "The path is a file."));
        }
        if self.index.entries.len() >= MOST_ENTRIES {
            return Err(failure(
                "QuotaExceededError",
                "The extension has too many files.",
            ));
        }
        Ok(())
    }

    fn change(&mut self, wish: &Wish) -> Result<Value, Failure> {
        let path = wish.path.as_str();
        match wish.name.as_str() {
            "get" => {
                match self.index.entries.get(path) {
                    Some(_) if wish.create && wish.exclusive => {
                        let text = "The file or directory exists already.";
                        return Err(failure("InvalidModificationError", text));
                    }
                    Some(entry) if entry.parts.is_none() != wish.directory => {
                        let text = "The path exists, but is not of the kind that was asked for.";
                        return Err(failure("TypeMismatchError", text));
                    }
                    Some(_) => {}
                    None if wish.create => {
                        self.check_place(path)?;
                        self.index
                            .entries
                            .insert(path.to_owned(), Entry::new(wish.directory));
                        self.save()?;
                    }
                    None => return Err(not_found()),
                }
                Ok(self.entry(path)?.describe(path))
            }
            "about" => Ok(self.entry(path)?.describe(path)),
            "list" => {
                self.entry(path)?;
                Ok(self
                    .within(path)
                    .map(|(path, entry)| entry.describe(path))
                    .collect())
            }
            "cut" => {
                self.cut(path, wish.position)?;
                Ok(json!({ "size": self.size(path)? }))
            }
            "remove" => {
                self.entry(path)?;
                let is_full = self.within(path).next().is_some();
                if !path.contains('/') || is_full && !wish.recursive {
                    let text = "The directory is not empty, or cannot be removed.";
                    return Err(failure("InvalidModificationError", text));
                }
                let old = self.take_out(path);
                self.save()?;
                self.delete_parts(old);
                Ok(Value::Null)
            }
            "move" | "copy" => {
                let to = wish.to.as_str();
                let entry = self.entry(path)?.clone();
                if to == path || is_in(to, path) || !path.contains('/') {
                    let text = "It cannot be put there.";
                    return Err(failure("InvalidModificationError", text));
                }
                self.check_place(to)?;
                // A file goes in the place of another.
                if let Some(there) = self.index.entries.get(to)
                    && (there.parts.is_none() || entry.parts.is_none())
                {
                    let text = "There is something with this name already.";
                    return Err(failure("InvalidModificationError", text));
                }
                let all: Vec<_> = (self.index.entries.iter())
                    .filter(|(name, _)| *name == path || is_in(name, path))
                    .map(|(name, entry)| (format!("{to}{}", &name[path.len()..]), entry.clone()))
                    .collect();
                if all.iter().any(|(name, _)| name.len() > LONGEST_PATH) {
                    return Err(failure("InvalidModificationError", "The name is too long."));
                }
                let old = self.take_out(to);
                if wish.name == "move" {
                    // The parts belong to the new ones.
                    self.take_out(path);
                    self.index.entries.extend(all);
                } else {
                    for (name, copied) in all {
                        self.index
                            .entries
                            .insert(name.clone(), Entry::new(copied.parts.is_none()));
                        for part in copied.parts.unwrap_or_default() {
                            let content = self.read_part(part)?;
                            let size = self.size(&name)?;
                            self.write(&name, size, &content)?;
                        }
                    }
                }
                self.save()?;
                self.delete_parts(old);
                Ok(self.entry(to)?.describe(to))
            }
            _ => Err(failure("NotSupportedError", "There is no such function.")),
        }
    }

    /// Takes something and all that is in it out of the index. Returns its parts.
    fn take_out(&mut self, path: &str) -> Vec<(u64, u64)> {
        let mut parts = Vec::new();
        self.index.entries.retain(|name, entry| {
            let is_kept = name != path && !is_in(name, path);
            if !is_kept {
                parts.extend(entry.parts.take().unwrap_or_default());
            }
            is_kept
        });
        parts
    }
}

fn is_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn wish(name: &str, path: &str) -> Wish {
        serde_json::from_value(json!({ "do": name, "path": path })).unwrap()
    }

    fn put(store: &mut Store, path: &str, content: &[u8]) {
        store
            .change(&Wish {
                create: true,
                ..wish("get", path)
            })
            .unwrap();
        store.write(path, 0, content).unwrap();
    }

    fn all(store: &Store, path: &str) -> Vec<u8> {
        store.read(path, 0..store.size(path).unwrap()).unwrap()
    }

    #[test]
    fn files_grow_and_change() {
        let folder = std::env::temp_dir().join(format!("sanderling-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let count = |folder: &Path| folder.read_dir().unwrap().count();
        let mut store = Store::open(folder.clone()).unwrap();
        let path = "persistent/a.webm";
        put(&mut store, path, b"0123");
        store.write(path, 4, b"4567").unwrap();
        // One part, and the index.
        assert_eq!(count(&folder), 2);
        assert_eq!(all(&store, path), b"01234567");
        store.write(path, 2, b"ab").unwrap();
        store.write(path, 7, b"xyz").unwrap();
        assert_eq!(all(&store, path), b"01ab456xyz");
        assert_eq!(store.read(path, 3..5).unwrap(), b"b4");
        assert_eq!(
            store.write(path, 11, b"x").unwrap_err().0,
            "InvalidStateError"
        );

        // Several parts.
        let large: Vec<u8> = (0..600_000_u32)
            .map(|number| (number % 251) as u8)
            .collect();
        let mut whole = large.clone();
        whole.extend(&large);
        put(&mut store, "persistent/large", &large);
        store.write("persistent/large", 600_000, &large).unwrap();
        store.write("persistent/large", 599_990, &[7; 20]).unwrap();
        whole[599_990..600_010].fill(7);
        assert!(all(&store, "persistent/large") == whole);
        assert_eq!(store.parts("persistent/large").unwrap().len(), 2);
        store.cut("persistent/large", 600_005).unwrap();
        assert!(all(&store, "persistent/large") == whole[..600_005]);
        store.cut(path, 12).unwrap();
        assert_eq!(all(&store, path), b"01ab456xyz\0\0");

        // It is all there again, but not what was temporary.
        put(&mut store, "temporary/b", b"b");
        assert_eq!(count(&folder), 5);
        let store = Store::open(folder.clone()).unwrap();
        assert_eq!(count(&folder), 4);
        assert_eq!(all(&store, path), b"01ab456xyz\0\0");
        assert_eq!(store.size("temporary/b").unwrap_err().0, "NotFoundError");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn folders() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-folders-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let mut store = Store::open(folder.clone()).unwrap();
        let mut failed = |wish: &Wish| store.change(wish).unwrap_err().0;
        let new = |path: &str, directory| Wish {
            create: true,
            directory,
            ..wish("get", path)
        };
        assert_eq!(failed(&new("persistent/none/a", false)), "NotFoundError");
        assert_eq!(failed(&new("elsewhere", true)), "NotFoundError");
        for name in [
            "persistent/..",
            "persistent/",
            "persistent/.",
            "persistent/a\\b",
        ] {
            assert_eq!(failed(&new(name, false)), "InvalidModificationError");
        }
        assert_eq!(
            failed(&wish("remove", "persistent")),
            "InvalidModificationError"
        );
        store.change(&new("persistent/films", true)).unwrap();
        put(&mut store, "persistent/films/a", b"a");
        put(&mut store, "persistent/filmsb", b"b");
        assert_eq!(
            store
                .change(&wish("remove", "persistent/films"))
                .unwrap_err()
                .0,
            "InvalidModificationError"
        );
        assert_eq!(
            store
                .change(&new("persistent/films/a/b", false))
                .unwrap_err()
                .0,
            "TypeMismatchError"
        );
        let to = |name, to: &str| Wish {
            to: to.into(),
            ..wish(name, "persistent/films")
        };
        assert!(store.change(&to("move", "persistent/films/c")).is_err());
        store.change(&to("copy", "persistent/copied")).unwrap();
        store.change(&to("move", "temporary/moved")).unwrap();
        assert_eq!(all(&store, "persistent/copied/a"), b"a");
        assert_eq!(all(&store, "temporary/moved/a"), b"a");
        let names = store.change(&wish("list", "persistent")).unwrap();
        let names: Vec<_> = names
            .as_array()
            .unwrap()
            .iter()
            .map(|it| it["path"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["persistent/copied", "persistent/filmsb"]);
        store
            .change(&Wish {
                recursive: true,
                ..wish("remove", "persistent/copied")
            })
            .unwrap();
        store.change(&wish("remove", "persistent/filmsb")).unwrap();
        assert_eq!(folder.read_dir().unwrap().count(), 2);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn addresses_and_ranges() {
        let id = "a".repeat(32);
        let place = |url: &str| place_of(&Url::parse(url).unwrap());
        let file = format!("filesystem:{SCHEME}://{id}/persistent/a%20b.webm");
        assert_eq!(place(&file), Some((id, "persistent/a b.webm".into())));
        assert_eq!(place("filesystem:https://a.example/persistent/a"), None);
        assert_eq!(place("https://a.example/"), None);
        assert_eq!(range("bytes=2-", 10), Some(2..10));
        assert_eq!(range("bytes=2-3", 10), Some(2..4));
        assert_eq!(range("bytes=2-30", 10), Some(2..10));
        assert_eq!(range("bytes=10-", 10), None);
        assert_eq!(range("bytes=-3", 10), None);
    }
}
