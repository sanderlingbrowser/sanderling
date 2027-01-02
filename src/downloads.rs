//! Saves files that pages offer. The network's threads write them to disk as they arrive, and the
//! window only looks at how far they are.

use std::collections::HashMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use net::download::{Download, DownloadHandler, Sink};
use percent_encoding::percent_decode_str;
use servo::{EventLoopWaker, WebViewId};

/// How many files a page can save after one click or key. More than one can be meant, but a page
/// must not be able to fill the disk.
const MOST_AT_ONCE: u32 = 5;
/// How long after a click or a key a page can do that. Later it can save one file, as some take a
/// while to put it together, and a frame none: that is most likely advertising.
const INPUT_LIMIT: Duration = Duration::from_secs(10);
/// How often the window hears about progress.
const PROGRESS: Duration = Duration::from_millis(200);
/// Some file systems allow no more than 255 bytes.
const LONGEST_NAME: usize = 180;
/// What unfinished files end with.
const UNFINISHED: &str = "part";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running,
    Done,
    Stopped,
    Failed(Problem),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    DiskFull,
    NoAccess,
    /// Something else with the file.
    File(String),
    /// The page tried to save more than it may without a click.
    Unasked,
    /// With what the engine says about it.
    Network(String),
    /// The server's answer, such as 404.
    Status(u16),
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DiskFull => formatter.write_str("The disk is full"),
            Self::NoAccess => formatter.write_str("The folder cannot be written to"),
            Self::Unasked => formatter.write_str("The page saves too much. Click there again"),
            Self::File(text) | Self::Network(text) => formatter.write_str(text),
            Self::Status(status) => write!(formatter, "The server answered with error {status}"),
        }
    }
}

#[derive(Clone)]
pub struct Item {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    pub url: String,
    pub mime_type: Option<String>,
    pub received: u64,
    pub length: Option<u64>,
    pub state: State,
    pub started: SystemTime,
    pub ended: Option<SystemTime>,
    /// The id and the name of the extension that has started it.
    pub extension: Option<(String, String)>,
    /// Whether an extension has deleted the file.
    pub is_removed: bool,
}

/// How to save something that did not come from a page.
#[derive(Clone, Default)]
pub struct Wish {
    /// Within the folder for downloads. See [`path_within`].
    pub path: Option<PathBuf>,
    /// Whether the file may take the place of one with the same name.
    pub replaces: bool,
    pub extension: Option<(String, String)>,
}

#[derive(Default)]
struct Shared {
    /// The latest last.
    items: Vec<Item>,
    /// Pages that a download has started from, for closing those that were opened only for it.
    started_from: Vec<WebViewId>,
    next_id: u64,
    /// Anywhere in the browser.
    last_input: Option<Instant>,
    /// Of tabs that have saved something or had a click or a key.
    allowances: HashMap<Option<WebViewId>, Allowance>,
    is_changed: bool,
    /// Grows with every change.
    version: u64,
    folder: PathBuf,
}

/// What a page can save. A click or a key counts only for the one that gets it: a page must not save
/// more because the user does something in another tab or in the browser's own interface.
#[derive(Default)]
struct Allowance {
    /// When the last one came to the page.
    on_page: Option<Instant>,
    /// When the last one was for the browser while this tab was shown, such as in the address bar.
    near_page: Option<Instant>,
    /// Files since then.
    started: u32,
    /// Whether the person knows that the page has tried to save more.
    is_told: bool,
}

impl Allowance {
    fn most(&self) -> u32 {
        if is_recent(self.on_page) { MOST_AT_ONCE } else { 1 }
    }
}

fn is_recent(input: Option<Instant>) -> bool {
    input.is_some_and(|input| input.elapsed() < INPUT_LIMIT)
}

impl Shared {
    fn changed(&mut self) {
        self.is_changed = true;
        self.version += 1;
    }
}

/// Whether a page can save a file.
enum Permission {
    Given,
    Refused,
    /// And the list says so. Once is enough for each click.
    RefusedAloud,
}

/// Every copy stands for the same downloads.
#[derive(Clone)]
pub struct Downloads {
    shared: Arc<Mutex<Shared>>,
    waker: Arc<dyn EventLoopWaker>,
}

impl Downloads {
    pub fn new(folder: PathBuf, waker: Arc<dyn EventLoopWaker>) -> Self {
        let shared = Shared {
            folder,
            ..Shared::default()
        };
        Self {
            shared: Arc::new(Mutex::new(shared)),
            waker,
        }
    }

    /// Saves in another folder from now on.
    pub fn set_folder(&self, folder: PathBuf) {
        self.shared().folder = folder;
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn items(&self) -> Vec<Item> {
        self.shared().items.clone()
    }

    /// Whether there is something new to show.
    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut self.shared().is_changed)
    }

    pub fn take_started_from(&self) -> Vec<WebViewId> {
        std::mem::take(&mut self.shared().started_from)
    }

    /// The user has clicked or pressed a key somewhere in the browser, with this tab on the screen.
    /// That can have been for opening a file in it, so it can save one more.
    pub fn note_input(&self, shown: Option<WebViewId>) {
        let now = Instant::now();
        let mut shared = self.shared();
        shared.last_input = Some(now);
        (shared.allowances).retain(|_, tab| tab.started > 0 || is_recent(tab.on_page));
        // What comes from no tab is not the page's either.
        for webview in [shown, None] {
            let tab = shared.allowances.entry(webview).or_default();
            tab.near_page = Some(now);
            tab.started = tab.started.min(tab.most() - 1);
            tab.is_told = false;
        }
    }

    /// The click or the key has gone to this page.
    pub fn note_page_input(&self, webview: WebViewId) {
        let tab = Allowance { on_page: Some(Instant::now()), ..Allowance::default() };
        self.shared().allowances.insert(Some(webview), tab);
    }

    /// Another program has opened this tab, most likely because the user has clicked there. So it can
    /// save one file. A page that is in it instead of a file gets no more than that either.
    pub fn allow_one(&self, webview: WebViewId) {
        self.shared().allowances.insert(Some(webview), Allowance::default());
    }

    /// The network's thread notices, and removes the file.
    pub fn stop(&self, id: u64) {
        self.change(id, |item| {
            if item.state == State::Running {
                item.state = State::Stopped;
                item.ended = Some(SystemTime::now());
            }
        });
    }

    /// Forgets some that are not running any more. The files stay.
    pub fn forget(&self, ids: &[u64]) {
        let mut shared = self.shared();
        (shared.items).retain(|item| item.state == State::Running || !ids.contains(&item.id));
        shared.changed();
        drop(shared);
        self.waker.wake();
    }

    /// Deletes a file that has been saved.
    pub fn remove_file(&self, id: u64) -> Result<(), String> {
        let item = self.items().into_iter().find(|item| item.id == id);
        let item = item.filter(|item| item.state == State::Done && !item.is_removed);
        let item = item.ok_or("There is no such file.")?;
        std::fs::remove_file(&item.path).map_err(|error| error.to_string())?;
        self.change(id, |item| item.is_removed = true);
        Ok(())
    }

    /// Changes whenever [`Downloads::items`] does.
    pub fn version(&self) -> u64 {
        self.shared().version
    }

    pub fn folder(&self) -> PathBuf {
        self.shared().folder.clone()
    }

    /// Forgets what is not running any more. The files stay.
    pub fn clear(&self) {
        let mut shared = self.shared();
        shared.items.retain(|item| item.state == State::Running);
        shared.changed();
    }

    /// Stops everything and removes unfinished files, for when the browser closes.
    pub fn close(&self) {
        let mut shared = self.shared();
        for item in &mut shared.items {
            if item.state == State::Running {
                item.state = State::Stopped;
                let _ = std::fs::remove_file(unfinished(&item.path));
            }
        }
    }

    fn change(&self, id: u64, change: impl FnOnce(&mut Item)) {
        let mut shared = self.shared();
        if let Some(item) = shared.items.iter_mut().find(|item| item.id == id) {
            change(item);
            shared.changed();
        }
        drop(shared);
        self.waker.wake();
    }

    pub fn is_running(&self, id: u64) -> bool {
        let shared = self.shared();
        let mut items = shared.items.iter();
        items.any(|item| item.id == id && item.state == State::Running)
    }

    fn allowed(&self, webview: Option<WebViewId>, is_in_frame: bool) -> Permission {
        let mut shared = self.shared();
        // A new tab may have been opened by the last click.
        let near_page = shared.last_input;
        let new = || Allowance { near_page, ..Allowance::default() };
        let tab = shared.allowances.entry(webview).or_insert_with(new);
        if is_in_frame && !is_recent(tab.on_page) && !is_recent(tab.near_page) {
            return Permission::Refused;
        }
        if tab.started < tab.most() {
            tab.started += 1;
            Permission::Given
        } else if std::mem::replace(&mut tab.is_told, true) {
            Permission::Refused
        } else {
            Permission::RefusedAloud
        }
    }
}

impl Downloads {
    /// Starts to save something, and returns its number. There is nothing to write to if the file
    /// could not be made.
    pub fn begin(&self, download: Download, wish: Wish) -> (u64, Option<Box<dyn Sink>>) {
        let mut folder = self.folder();
        let name = match &wish.path {
            Some(path) => {
                folder.extend(path.parent());
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into()
            }
            None => file_name(&download),
        };
        let opened = std::fs::create_dir_all(&folder)
            .and_then(|()| create(&folder, &name, wish.replaces))
            .map_err(|error| describe(&error));
        let (path, file, state) = match opened {
            Ok((path, file)) => (path, Some(file), State::Running),
            Err(error) => (folder.join(&name), None, State::Failed(error)),
        };
        let id = self.add(&download, wish.extension, path.clone(), state);
        let sink = file.map(|file| {
            Box::new(Saving {
                downloads: self.clone(),
                id,
                path,
                replaces: wish.replaces,
                file: Some(file),
                received: 0,
                told_at: Instant::now(),
                address: download.url.to_string(),
            }) as Box<dyn Sink>
        });
        (id, sink)
    }

    /// Lists something that could not even start.
    pub fn failed(&self, download: &Download, wish: Wish, problem: Problem) -> u64 {
        let path = wish.path.unwrap_or_else(|| file_name(download).into());
        let path = self.folder().join(path);
        self.add(download, wish.extension, path, State::Failed(problem))
    }

    fn add(
        &self,
        download: &Download,
        extension: Option<(String, String)>,
        path: PathBuf,
        state: State,
    ) -> u64 {
        let now = SystemTime::now();
        let mut shared = self.shared();
        shared.next_id += 1;
        let id = shared.next_id;
        shared.items.push(Item {
            id,
            name: name_of(&path),
            path,
            url: download.url.to_string(),
            mime_type: download.mime_type.clone(),
            received: 0,
            length: download.length,
            ended: (state != State::Running).then_some(now),
            state,
            started: now,
            extension,
            is_removed: false,
        });
        shared.started_from.extend(download.webview);
        shared.changed();
        drop(shared);
        self.waker.wake();
        id
    }
}

impl DownloadHandler for Downloads {
    fn start(&self, download: Download) -> Option<Box<dyn Sink>> {
        match self.allowed(download.webview, download.is_in_frame) {
            Permission::Given => self.begin(download, Wish::default()).1,
            Permission::Refused => None,
            Permission::RefusedAloud => {
                self.failed(&download, Wish::default(), Problem::Unasked);
                None
            }
        }
    }
}

/// A file that is being written.
struct Saving {
    downloads: Downloads,
    id: u64,
    path: PathBuf,
    replaces: bool,
    /// None once it is closed.
    file: Option<File>,
    received: u64,
    told_at: Instant,
    address: String,
}

impl Saving {
    fn end(&mut self, state: State) {
        let received = self.received;
        self.downloads.change(self.id, |item| {
            item.received = received;
            item.state = state;
            item.ended = Some(SystemTime::now());
        });
    }

    /// Gives the file its own name.
    fn complete(&mut self) -> std::io::Result<()> {
        self.file.take().map_or(Ok(()), |file| file.sync_all())?;
        let unfinished = unfinished(&self.path);
        if !self.replaces && self.path.exists() {
            // Something else has taken the name in the meantime.
            let folder = self.path.parent().unwrap_or(Path::new(""));
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            // What this opens is removed again when `self` is dropped.
            self.path = create(folder, &name, false)?.0;
        }
        std::fs::rename(&unfinished, &self.path)?;
        mark_as_downloaded(&self.path, &self.address);
        let path = self.path.clone();
        self.downloads.change(self.id, |item| {
            item.name = name_of(&path);
            item.path = path;
        });
        Ok(())
    }
}

impl Sink for Saving {
    fn write(&mut self, bytes: &[u8]) -> bool {
        if !self.is_wanted() {
            return false;
        }
        let Some(file) = &mut self.file else {
            return false;
        };
        if let Err(error) = file.write_all(bytes) {
            self.end(State::Failed(describe(&error)));
            return false;
        }
        self.received += bytes.len() as u64;
        if self.told_at.elapsed() >= PROGRESS {
            self.told_at = Instant::now();
            let received = self.received;
            self.downloads
                .change(self.id, |item| item.received = received);
        }
        true
    }

    fn is_wanted(&self) -> bool {
        self.downloads.is_running(self.id)
    }

    fn finish(mut self: Box<Self>, result: Result<(), String>) {
        if !self.is_wanted() {
            return;
        }
        let result = result
            .map_err(Problem::Network)
            .and_then(|()| self.complete().map_err(|error| describe(&error)));
        self.end(match result {
            Ok(()) => State::Done,
            Err(error) => State::Failed(error),
        });
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        self.file.take();
        // Gone already if everything went well.
        let _ = std::fs::remove_file(unfinished(&self.path));
    }
}

fn describe(error: &std::io::Error) -> Problem {
    match error.kind() {
        ErrorKind::StorageFull => Problem::DiskFull,
        ErrorKind::PermissionDenied => Problem::NoAccess,
        _ => Problem::File(error.to_string()),
    }
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn unfinished(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".");
    name.push(UNFINISHED);
    path.with_file_name(name)
}

/// Opens a file for a download. A number is added to the name if there is such a file already,
/// unless this one is to take its place.
fn create(folder: &Path, name: &str, replaces: bool) -> std::io::Result<(PathBuf, File)> {
    let (stem, extension) = split(name);
    for number in 0..1000 {
        let path = folder.join(match number {
            0 => name.to_owned(),
            _ => format!("{stem} ({number}){extension}"),
        });
        if path.exists() && !(replaces && path.is_file()) {
            continue;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(unfinished(&path));
        match file {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// The name without what comes after its last dot, and that with the dot.
fn split(name: &str) -> (&str, &str) {
    let stem = name.strip_suffix(".gz").unwrap_or(name);
    // Such as `.tar.gz`.
    match stem.rfind('.') {
        Some(dot) if dot > 0 && (stem.len() == name.len() || stem.ends_with(".tar")) => {
            name.split_at(dot)
        }
        _ if stem.len() < name.len() && !stem.is_empty() => name.split_at(stem.len()),
        _ => (name, ""),
    }
}

/// What to call a file: what the server says, then the link, then the address.
pub fn file_name(download: &Download) -> String {
    let given = download
        .disposition
        .as_deref()
        .and_then(name_in_disposition)
        .or_else(|| download.name.clone());
    let has_path = matches!(download.url.scheme(), "http" | "https");
    let name = given
        .map(|name| safe(&name))
        .filter(|name| !name.is_empty())
        .or_else(|| {
            let last = download.url.path().rsplit('/').next();
            let last = percent_decode_str(last.filter(|_| has_path)?).decode_utf8_lossy();
            Some(safe(&last)).filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| "download".into());
    if !split(&name).1.is_empty() {
        return name;
    }
    let extension = download
        .mime_type
        .as_deref()
        .filter(|mime_type| *mime_type != "application/octet-stream")
        .and_then(extension_for);
    match extension {
        Some(extension) => format!("{name}.{extension}"),
        None => name,
    }
}

fn extension_for(mime_type: &str) -> Option<&'static str> {
    // The others have one that everyone uses among several that nobody does.
    Some(match mime_type {
        "text/plain" => "txt",
        "text/html" => "html",
        "image/jpeg" => "jpg",
        "image/tiff" => "tif",
        "audio/mpeg" => "mp3",
        "video/mp4" => "mp4",
        "application/zip" | "application/x-zip-compressed" => "zip",
        _ => mime_guess::get_mime_extensions_str(mime_type)?.first()?,
    })
}

/// The name in a `Content-Disposition` header. `filename*` has an encoding, and goes first.
fn name_in_disposition(header: &[u8]) -> Option<String> {
    // Some servers send names as they are.
    let header = match std::str::from_utf8(header) {
        Ok(header) => header.to_owned(),
        Err(_) => header.iter().map(|byte| char::from(*byte)).collect(),
    };
    let mut plain = None;
    for part in parts(&header) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = unquoted(value.trim());
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let mut pieces = value.splitn(3, '\'');
                let (encoding, _, name) = (pieces.next()?, pieces.next(), pieces.next());
                let Some(name) = name else { continue };
                let bytes: Vec<u8> = percent_decode_str(name).collect();
                return Some(if encoding.eq_ignore_ascii_case("iso-8859-1") {
                    bytes.into_iter().map(char::from).collect()
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                });
            }
            "filename" => {
                // Not in the standard, but common, and other browsers read it.
                let decoded = percent_decode_str(&value).decode_utf8().ok();
                plain = Some(decoded.map_or(value.clone(), |name| name.into_owned()));
            }
            _ => {}
        }
    }
    plain
}

/// Splits at semicolons that are not between quotes.
fn parts(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut is_quoted, mut is_escaped) = (0, false, false);
    for (index, character) in header.char_indices() {
        match character {
            _ if is_escaped => is_escaped = false,
            '\\' if is_quoted => is_escaped = true,
            '"' => is_quoted = !is_quoted,
            ';' if !is_quoted => {
                parts.push(&header[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[start..]);
    parts
}

fn unquoted(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"') else {
        return value.to_owned();
    };
    let mut text = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => break,
            '\\' => text.extend(characters.next()),
            _ => text.push(character),
        }
    }
    text
}

/// Makes a name that is only a name, on every system. A page must not choose the folder, hide what
/// kind of file it is, or name a device.
pub fn safe(name: &str) -> String {
    // Only the last part, whichever system it is from.
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name
        .chars()
        .filter(|character| {
            // Control characters and invisible ones, which would hide what kind of file it is.
            !character.is_control()
                && !matches!(character,
                    '\u{00ad}' | '\u{034f}' | '\u{061c}' |
                    '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' |
                    '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' |
                    '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' |
                    '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' |
                    '\u{e0000}'..='\u{e0fff}')
        })
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            _ => character,
        })
        .collect();
    // Windows drops dots and spaces at the end. A dot at the start hides a file elsewhere.
    let name = name.trim_matches(|character: char| character == '.' || character.is_whitespace());
    let (stem, extension) = split(name);
    let mut extension = extension.to_owned();
    // Windows acts on these, so a download must not end up being one.
    let lower = extension.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        ".lnk"
            | ".scf"
            | ".url"
            | ".local"
            | ".library-ms"
            | ".searchconnector-ms"
            | ".search-ms"
            | ".settingcontent-ms"
    ) {
        extension.push_str(".download");
    }
    let mut stem = stem.to_owned();
    // Explorer reads this one just for showing the folder.
    if name.eq_ignore_ascii_case("desktop.ini") {
        stem.insert(0, '_');
    }
    let device = stem.split('.').next().unwrap_or_default().trim_end();
    if is_device(device) {
        stem.insert(0, '_');
    }
    let mut room = LONGEST_NAME.saturating_sub(extension.len());
    if room < 20 {
        // No extension is that long.
        stem.push_str(&extension);
        extension.clear();
        room = LONGEST_NAME;
    }
    while stem.len() > room {
        stem.pop();
    }
    stem + &extension
}

/// Where an extension wants to have a file, within the folder for downloads. None if that is
/// somewhere else.
pub fn path_within(path: &str) -> Option<PathBuf> {
    path.split(['/', '\\'])
        .map(|part| {
            let part = Some(part).filter(|part| *part != "..").map(safe)?;
            (!part.is_empty()).then_some(part)
        })
        .collect()
}

/// Names that Windows keeps for itself, with any extension.
fn is_device(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    if matches!(
        name.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let number = name.strip_prefix("COM").or(name.strip_prefix("LPT"));
    number.is_some_and(|number| {
        let mut characters = number.chars();
        matches!(
            (characters.next(), characters.next()),
            (Some('0'..='9' | '¹' | '²' | '³'), None)
        )
    })
}

/// Makes Windows check the file before it runs it, and warn about it.
#[cfg(windows)]
fn mark_as_downloaded(path: &Path, address: &str) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    // Without what may be secret in it.
    let site = address
        .split(['?', '#'])
        .next()
        .filter(|address| address.starts_with("http"));
    // Nothing says where someone has been in a private window.
    let site = site.filter(|_| !crate::is_private());
    let site = site.map_or(String::new(), |site| format!("HostUrl={site}\r\n"));
    // Not every file system has a place for it.
    let _ = std::fs::write(stream, format!("[ZoneTransfer]\r\nZoneId=3\r\n{site}"));
}

/// Makes macOS check a program before it runs it, and ask first.
#[cfg(target_os = "macos")]
fn mark_as_downloaded(path: &Path, _: &str) {
    use std::os::unix::ffi::OsStrExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let seconds = now.map_or(0, |now| now.as_secs());
    // The flags that other browsers set, the time and who downloaded it.
    let mark = format!("0081;{seconds:08x};{};", crate::NAME);
    // SAFETY: the names end with a zero, and the mark is as long as it says. Not every file system
    // has a place for it.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            mark.as_ptr().cast(),
            mark.len(),
            0,
            0,
        )
    };
}

#[cfg(not(any(windows, target_os = "macos")))]
fn mark_as_downloaded(_: &Path, _: &str) {}

/// Shows a file in the system's file manager. It is up to the user to open it from there.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer has rules of its own for quotes. A name on Windows has none in it.
        let mut explorer = std::process::Command::new("explorer.exe");
        run(explorer.raw_arg(format!("/select,\"{}\"", path.display())));
    }
    #[cfg(target_os = "macos")]
    run(std::process::Command::new("open").arg("-R").arg(path));
    #[cfg(not(any(windows, target_os = "macos")))]
    show_folder(path.parent().unwrap_or(path));
}

/// Shows a folder in the system's file manager.
pub fn show_folder(path: &Path) {
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    run(std::process::Command::new(program).arg(path));
}

fn run(command: &mut std::process::Command) {
    if let Ok(mut process) = command.spawn() {
        // Otherwise it stays around as a zombie on Linux and macOS.
        std::thread::spawn(move || process.wait());
    }
}

/// The user's folder for downloads.
#[cfg(windows)]
pub fn folder() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};

    let mut path = std::ptr::null_mut();
    // SAFETY: the arguments are as described, and the text is only read when that worked. It ends
    // with a zero, and is freed once, also when it did not work.
    unsafe {
        let result = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut path);
        let folder = (result >= 0 && !path.is_null()).then(|| {
            let length = (0..).take_while(|index| *path.add(*index) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, length)).into()
        });
        CoTaskMemFree(path.cast());
        folder
    }
}

#[cfg(not(windows))]
pub fn folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let settings = std::env::var_os("XDG_CONFIG_HOME").map_or(home.join(".config"), PathBuf::from);
    let chosen = std::fs::read_to_string(settings.join("user-dirs.dirs"))
        .ok()
        .and_then(|text| {
            let line = text
                .lines()
                .find_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
            let folder = line.trim_matches('"');
            Some(match folder.strip_prefix("$HOME/") {
                Some(folder) => home.join(folder),
                None => PathBuf::from(folder),
            })
        })
        .filter(|folder| folder.is_absolute());
    Some(chosen.unwrap_or(home.join("Downloads")))
}

/// Such as `3.2 MB`.
pub fn size(bytes: u64) -> String {
    let mut amount = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if amount < 999.5 {
            break;
        }
        amount /= 1000.0;
        unit = next;
    }
    match unit {
        "B" => format!("{bytes} B"),
        _ if amount < 9.95 => format!("{amount:.1} {unit}"),
        _ => format!("{amount:.0} {unit}"),
    }
}

#[cfg(test)]
mod tests {
    use servo_base::id::{PainterId, PipelineNamespace, PipelineNamespaceId};

    use super::*;

    struct Nobody;

    impl EventLoopWaker for Nobody {
        fn clone_box(&self) -> Box<dyn EventLoopWaker> {
            Box::new(Self)
        }

        fn wake(&self) {}
    }

    fn download(url: &str, disposition: &str) -> Download {
        Download {
            url: url::Url::parse(url).unwrap().into(),
            webview: None,
            is_in_frame: false,
            name: None,
            disposition: (!disposition.is_empty()).then(|| disposition.into()),
            mime_type: None,
            length: None,
        }
    }

    #[test]
    fn names() {
        let name = |url, disposition| file_name(&download(url, disposition));
        assert_eq!(name("https://a.test/b/c%20d.zip?e=f", ""), "c d.zip");
        assert_eq!(name("https://a.test/", ""), "download");
        assert_eq!(name("blob:https://a.test/1234", ""), "download");
        let url = "https://a.test/get";
        assert_eq!(name(url, "attachment"), "get");
        assert_eq!(name(url, "attachment; filename=a.pdf"), "a.pdf");
        assert_eq!(
            name(url, r#"attachment; filename="a;b \"c\".pdf""#),
            "a;b _c_.pdf"
        );
        assert_eq!(
            name(
                url,
                "attachment; filename=\"x.txt\"; filename*=UTF-8''%e2%82%ac.txt"
            ),
            "€.txt"
        );
        assert_eq!(
            name(url, "attachment; filename*=iso-8859-1'en'%e9.txt"),
            "é.txt"
        );
        assert_eq!(name(url, "attachment; filename=\"\""), "get");

        let mut typed = download(url, "");
        typed.mime_type = Some("application/pdf".into());
        assert_eq!(file_name(&typed), "get.pdf");
        typed.name = Some("report.v2.pdf".into());
        assert_eq!(file_name(&typed), "report.v2.pdf");
    }

    #[test]
    fn names_are_only_names() {
        assert_eq!(safe("../../.bashrc"), "bashrc");
        assert_eq!(safe(r"C:\Windows\system.ini"), "system.ini");
        assert_eq!(safe("a.txt:hidden.exe"), "a.txt_hidden.exe");
        assert_eq!(safe("photo\u{202e}gpj.exe"), "photogpj.exe");
        // Invisible default-ignorable characters must not hide a name's real extension.
        assert_eq!(safe("report.pdf\u{034f}.exe"), "report.pdf.exe");
        assert_eq!(safe("report.pdf\u{061c}.exe"), "report.pdf.exe");
        assert_eq!(safe("report.pdf\u{180e}.exe"), "report.pdf.exe");
        assert_eq!(safe("report.pdf\u{fe0f}.exe"), "report.pdf.exe");
        assert_eq!(safe("a.exe. . "), "a.exe");
        assert_eq!(safe("CON.txt"), "_CON.txt");
        assert_eq!(safe("com1"), "_com1");
        assert_eq!(safe("com10.txt"), "com10.txt");
        assert_eq!(safe("a.LNK"), "a.LNK.download");
        assert_eq!(safe("a.library-ms"), "a.library-ms.download");
        assert_eq!(safe("Desktop.ini"), "_Desktop.ini");
        assert_eq!(safe(" .. "), "");
        let long = safe(&format!("{}.zip", "é".repeat(300)));
        assert!(long.len() <= LONGEST_NAME && long.ends_with("é.zip"));
        assert!(safe(&format!("a.{}", "b".repeat(300))).len() <= LONGEST_NAME);
    }

    #[test]
    fn paths_stay_within() {
        let path = |path| path_within(path).map(|path| path.to_string_lossy().replace('\\', "/"));
        assert_eq!(path("a.txt").unwrap(), "a.txt");
        assert_eq!(path(r"a/b\c: d.txt").unwrap(), "a/b/c_ d.txt");
        for wrong in [
            "",
            "/a",
            "a/",
            "a/../b",
            "../a",
            r"\\server\a",
            r"C:\..\a",
            "a/. /b",
        ] {
            assert_eq!(path(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn extensions() {
        assert_eq!(split("a.b.c"), ("a.b", ".c"));
        assert_eq!(split("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split("a.gz"), ("a", ".gz"));
        assert_eq!(split("a.b.gz"), ("a.b", ".gz"));
        assert_eq!(split("a"), ("a", ""));
        assert_eq!(split(".a"), (".a", ""));
        assert_eq!(split(".gz"), (".gz", ""));
    }

    #[test]
    fn sizes() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_000), "1.0 KB");
        assert_eq!(size(9_960), "10 KB");
        assert_eq!(size(999_600), "1.0 MB");
        assert_eq!(size(3_210_000_000), "3.2 GB");
    }

    #[test]
    fn one_without_a_click() {
        let folder = std::env::temp_dir().join(format!("one-download-{}", std::process::id()));
        let downloads = Downloads::new(folder.clone(), Arc::new(Nobody));
        let start = |is_in_frame| {
            let mut download = download("https://a.test/a.txt", "");
            download.is_in_frame = is_in_frame;
            downloads.start(download).is_some()
        };
        assert_eq!(
            [start(true), start(false), start(false)],
            [false, true, false]
        );
        // One in the browser's own interface is good for one more, also from a frame.
        downloads.note_input(None);
        assert_eq!([start(true), start(true), start(false)], [true, false, false]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn from_other_programs() {
        PipelineNamespace::install(PipelineNamespaceId(1));
        let folder = std::env::temp_dir().join(format!("outside-downloads-{}", std::process::id()));
        let downloads = Downloads::new(folder.clone(), Arc::new(Nobody));
        let start = |webview, is_in_frame| {
            let mut download = download("https://a.test/a.txt", "");
            download.webview = Some(webview);
            download.is_in_frame = is_in_frame;
            downloads.start(download).is_some()
        };
        let [page, first, second, third] = [(); 4].map(|()| WebViewId::new(PainterId::next()));
        assert!(start(page, false) && !start(page, false));
        // Each of them can save its file, but nothing more, and no other tab gets anything of that.
        for tab in [first, second] {
            downloads.allow_one(tab);
            assert!(!start(tab, true), "a frame");
            assert!(start(tab, false));
            assert!(!start(tab, false) && !start(tab, false));
            assert!(!start(page, false));
        }
        // The list says it once for the page and for each tab.
        let is_refused = |item: &Item| item.state == State::Failed(Problem::Unasked);
        let count = || downloads.items().iter().filter(|item| is_refused(item)).count();
        assert_eq!(count(), 3);
        downloads.allow_one(third);
        downloads.note_page_input(third);
        let saved = [(); 6].map(|()| start(third, false));
        assert_eq!(saved, [true, true, true, true, true, false]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn input_counts_for_one_page() {
        PipelineNamespace::install(PipelineNamespaceId(1));
        let folder = std::env::temp_dir().join(format!("input-downloads-{}", std::process::id()));
        let downloads = Downloads::new(folder.clone(), Arc::new(Nobody));
        let save = |webview| {
            let start = || {
                let mut download = download("https://a.test/a.txt", "");
                download.webview = Some(webview);
                downloads.start(download).is_some()
            };
            [(); 7].into_iter().filter(|()| start()).count()
        };
        let pass = |webview, time: Duration| {
            let mut shared = downloads.shared();
            let tab = shared.allowances.get_mut(&Some(webview)).unwrap();
            tab.on_page = tab.on_page.and_then(|input| input.checked_sub(time));
        };
        let [page, other, opened] = [(); 3].map(|()| WebViewId::new(PainterId::next()));
        downloads.note_page_input(page);
        assert_eq!(save(page), 5);
        // A key for the browser, such as F6, is no click on the page. It is good for one file.
        downloads.note_input(Some(page));
        assert_eq!(save(page), 1);
        pass(page, INPUT_LIMIT);
        downloads.note_input(Some(page));
        assert_eq!(save(page), 1);
        // What the user does in another tab is nothing for this one.
        for _ in 0..3 {
            downloads.note_input(Some(other));
            downloads.note_page_input(other);
            assert_eq!(save(page), 0);
        }
        assert_eq!([save(other), save(opened)], [5, 1]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn saving() {
        let folder = std::env::temp_dir().join(format!("downloads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let downloads = Downloads::new(folder.clone(), Arc::new(Nobody));
        PipelineNamespace::install(PipelineNamespaceId(1));
        let page = WebViewId::new(PainterId::next());
        let start = |name| {
            let mut download = download("https://a.test/a.txt", name);
            download.webview = Some(page);
            downloads.start(download)
        };
        let files = || {
            let mut files: Vec<_> = std::fs::read_dir(&folder)
                .unwrap()
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect();
            files.sort();
            files
        };

        downloads.note_page_input(page);
        // Two with the same name at the same time.
        let (mut first, mut second) = (start("").unwrap(), start("").unwrap());
        assert!(first.write(b"one") && second.write(b"two") && second.write(b"!"));
        assert_eq!(files(), ["a (1).txt.part", "a.txt.part"]);
        first.finish(Ok(()));
        second.finish(Ok(()));
        assert_eq!(files(), ["a (1).txt", "a.txt"]);
        assert_eq!(std::fs::read(folder.join("a (1).txt")).unwrap(), b"two!");

        // Something else takes the name before the end.
        let mut third = start("attachment; filename=b.txt").unwrap();
        assert!(third.write(b"three"));
        std::fs::write(folder.join("b.txt"), "mine").unwrap();
        third.finish(Ok(()));
        assert_eq!(files(), ["a (1).txt", "a.txt", "b (1).txt", "b.txt"]);
        assert_eq!(std::fs::read(folder.join("b.txt")).unwrap(), b"mine");

        // One that breaks off, and one that is stopped.
        let mut fourth = start("").unwrap();
        assert!(fourth.write(b"four"));
        fourth.finish(Err("The connection broke off".into()));
        let mut fifth = start("").unwrap();
        downloads.stop(5);
        assert!(!fifth.is_wanted() && !fifth.write(b"five"));
        drop(fifth);
        assert_eq!(files().len(), 4);

        // No more without a click. The list says so once.
        assert!(start("").is_none());
        assert!(start("").is_none());
        let items = downloads.items();
        assert_eq!(items.len(), 6);
        assert_eq!(items[5].state, State::Failed(Problem::Unasked));
        downloads.note_page_input(page);
        assert!(start("").is_some());

        // An extension's, which takes the place of an older file.
        let begin = |disposition| {
            let wish = Wish {
                path: path_within("new/b.txt"),
                replaces: true,
                ..Wish::default()
            };
            downloads.begin(download("https://a.test/a.txt", disposition), wish)
        };
        for content in ["old", "new"] {
            let (_, sink) = begin("");
            let mut sink = sink.unwrap();
            assert!(sink.write(content.as_bytes()));
            sink.finish(Ok(()));
        }
        let (id, sink) = begin("");
        drop(sink);
        assert_eq!(std::fs::read(folder.join("new/b.txt")).unwrap(), b"new");
        assert!(downloads.remove_file(id).is_err());
        downloads.remove_file(id - 1).unwrap();
        assert!(!folder.join("new/b.txt").exists());

        let states: Vec<_> = downloads
            .items()
            .into_iter()
            .map(|item| item.state)
            .collect();
        assert_eq!(states[..3], [State::Done, State::Done, State::Done]);
        assert!(matches!(states[3], State::Failed(_)));
        assert_eq!(states[4], State::Stopped);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
