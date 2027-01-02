//! `chrome.downloads`. The network's threads save the files, and the rest works on the browser's
//! list of downloads.

use std::cmp::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use bytes::Bytes;
use content_security_policy::Violation;
use cookie::time::OffsetDateTime;
use cookie::time::format_description::well_known::Rfc3339;
use net::async_runtime::spawn_task;
use net::download::{Download, Sink, save};
use net::fetch::methods::FetchContext;
use net_traits::FetchTaskTarget;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{CacheMode, CredentialsMode, Origin, RequestMode, ResponseTainting};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::ServoUrl;
use servo::protocol_handler::{Request, Response};
use tokio::sync::oneshot;

use super::files::{self, FILES_SCHEME};
use super::manifest::Extension;
use super::protocol::SCHEME;
use crate::downloads::{
    Downloads, Item, Problem, State, Wish, path_within, show_folder, show_in_folder,
};
use crate::local_network::LocalNetwork;

/// How many `search` returns if it does not say.
const LIMIT: usize = 1000;

/// What `api.js` asks for in the address.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    url: String,
    filename: Option<String>,
    conflict_action: Option<String>,
}

/// Starts to save what an address has, and returns the download's number. `request` is the one
/// from the extension's page, with the headers and the content to send.
pub async fn start(
    downloads: Downloads,
    extension: Arc<Extension>,
    options: &str,
    request: Request,
    context: FetchContext,
    local_network: &LocalNetwork,
) -> Result<u64, String> {
    if !extension.has_permission("downloads") {
        return Err("The extension does not have the permission for this.".into());
    }
    let options: Options = serde_json::from_str(options).map_err(|error| error.to_string())?;
    let url = ServoUrl::parse(&options.url).map_err(|_| "Invalid URL.")?;
    let is_open = match url.scheme() {
        "http" | "https" | "data" => true,
        // Only the extension's own files, and what its pages have made.
        "blob" | SCHEME => matches!(&request.origin, Origin::Origin(own) if url.origin() == *own),
        FILES_SCHEME => {
            let is_own = |own: &str| ServoUrl::parse(own).is_ok_and(|own| files::owns(&own, &url));
            matches!(&request.origin, Origin::Origin(own) if is_own(&own.ascii_serialization()))
        }
        _ => false,
    };
    if !is_open {
        return Err("Invalid URL.".into());
    }
    // As for an address that the user has opened, wherever its name leads.
    local_network.allow(url.host_str().unwrap_or_default());
    let path = match options.filename.as_deref() {
        None | Some("") => None,
        Some(name) => Some(path_within(name).ok_or("Invalid filename.")?),
    };
    let wish = Wish {
        path,
        replaces: options.conflict_action.as_deref() == Some("overwrite"),
        extension: Some((extension.id.clone(), extension.name.clone())),
    };
    let (sender, receiver) = oneshot::channel();
    let mut saver = Saver {
        downloads: downloads.clone(),
        url: url.clone(),
        wish: Some(wish),
        started: Some(sender),
        sink: None,
        left: None,
    };
    let running = Arc::new(Mutex::new(None));
    let started = running.clone();
    let request = request_for(request, url);
    spawn_task(async move {
        let is_wanted = || {
            let id: Option<u64> = *running.lock().unwrap_or_else(PoisonError::into_inner);
            id.is_none_or(|id| downloads.is_running(id))
        };
        save(request, &mut saver, &context, is_wanted).await;
    });
    let id = receiver.await.map_err(|_| "The download was stopped.")?;
    *started.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
    Ok(id)
}

/// The same request, as if the user had opened the address.
fn request_for(mut request: Request, url: ServoUrl) -> Request {
    if matches!(url.scheme(), "http" | "https") {
        request.origin = Origin::Origin(url.origin());
    }
    request.mode = RequestMode::Navigate;
    request.url_list = vec![UrlWithBlobClaim::from_url_without_having_claimed_blob(url)];
    request.credentials_mode = CredentialsMode::Include;
    request.cache_mode = CacheMode::NoStore;
    request.response_tainting = ResponseTainting::Basic;
    request
}

/// Gives what arrives to a file.
struct Saver {
    downloads: Downloads,
    url: ServoUrl,
    /// None once the download is listed.
    wish: Option<Wish>,
    /// Gets the download's number.
    started: Option<oneshot::Sender<u64>>,
    sink: Option<Box<dyn Sink>>,
    /// How many bytes are missing, if the server has said how many there are.
    left: Option<u64>,
}

impl Saver {
    fn begin(&mut self, response: &Response) {
        let Some(wish) = self.wish.take() else {
            return;
        };
        let actual = response.actual_response();
        let header = |name| actual.headers.get(name).map(|value| value.as_bytes());
        let text = |name| std::str::from_utf8(header(name)?).ok();
        self.left = text(http::header::CONTENT_LENGTH)
            .filter(|_| header(http::header::CONTENT_ENCODING).is_none())
            .and_then(|length| length.trim().parse().ok());
        let mime_type = text(http::header::CONTENT_TYPE)
            .and_then(|kind| kind.split(';').next())
            .map(|kind| kind.trim().to_ascii_lowercase());
        let download = Download {
            url: response.url().unwrap_or(&self.url).clone(),
            webview: None,
            is_in_frame: false,
            name: None,
            disposition: header(http::header::CONTENT_DISPOSITION).map(<[u8]>::to_vec),
            mime_type,
            length: self.left,
        };
        let problem = if let Some(error) = response.get_network_error() {
            Some(Problem::Network(format!("{error:?}")))
        } else if !actual.status.is_success() {
            Some(Problem::Status(actual.status.raw_code()))
        } else {
            None
        };
        let id = match problem {
            Some(problem) => self.downloads.failed(&download, wish, problem),
            None => {
                let (id, sink) = self.downloads.begin(download, wish);
                self.sink = sink;
                id
            }
        };
        if let Some(started) = self.started.take() {
            // Nobody waits any more if the page has closed.
            let _ = started.send(id);
        }
    }
}

impl FetchTaskTarget for Saver {
    fn process_request_body(&mut self, _: &Request) {}

    fn process_response(&mut self, _: &Request, response: &Response) {
        self.begin(response);
    }

    fn process_response_chunk(&mut self, _: &Request, chunk: Bytes) {
        if let Some(left) = &mut self.left {
            *left = left.saturating_sub(chunk.len() as u64);
        }
        if let Some(sink) = &mut self.sink
            && !sink.write(&chunk)
        {
            self.sink = None;
        }
    }

    fn process_response_eof(&mut self, _: &Request, response: &Response) {
        self.begin(response);
        let is_whole = !response.is_network_error() && self.left.is_none_or(|left| left == 0);
        if let Some(sink) = self.sink.take() {
            sink.finish(match is_whole {
                true => Ok(()),
                false => Err("The connection broke off".into()),
            });
        }
    }

    fn process_csp_violations(&mut self, _: &Request, _: Vec<Violation>) {}

    fn process_response_length_hint(&mut self, _: &Request, _: usize) {}
}

/// Carries out `chrome.downloads.{name}(first)`.
pub fn call(
    downloads: &Downloads,
    extension: &Extension,
    name: &str,
    first: &Value,
) -> Result<Value, String> {
    if !extension.has_permission("downloads") {
        return Err("The extension does not have the permission for this.".into());
    }
    let item = || {
        let id = first.as_u64();
        let items = downloads.items();
        let item = items.into_iter().find(|item| Some(item.id) == id);
        item.ok_or("Invalid downloadId.")
    };
    match name {
        "search" => {
            let found = search(downloads.items(), first)?;
            Ok(found.iter().map(describe).collect())
        }
        "erase" => {
            let ids: Vec<_> = search(downloads.items(), first)?
                .iter()
                .filter(|item| item.state != State::Running)
                .map(|item| item.id)
                .collect();
            downloads.forget(&ids);
            Ok(json!(ids))
        }
        "cancel" => {
            // It is no mistake if there is nothing to stop.
            if let Ok(item) = item() {
                downloads.stop(item.id);
            }
            Ok(Value::Null)
        }
        "removeFile" => {
            downloads.remove_file(item()?.id)?;
            Ok(Value::Null)
        }
        "show" => {
            show_in_folder(&item()?.path);
            Ok(Value::Null)
        }
        // Some files are programs, so it is up to the user to open one from there.
        "open" if extension.has_permission("downloads.open") => {
            let item = item()?;
            if item.state != State::Done {
                return Err("The download is not complete.".into());
            }
            show_in_folder(&item.path);
            Ok(Value::Null)
        }
        "open" => Err("The extension needs the permission downloads.open for this.".into()),
        "showDefaultFolder" => {
            show_folder(&downloads.folder());
            Ok(Value::Null)
        }
        _ => Err(format!("Sanderling does not support downloads.{name} yet.")),
    }
}

/// What a script sees as `DownloadItem`.
fn describe(item: &Item) -> Value {
    let mut details = describe_unchecked(item);
    details["exists"] = json!(item.state != State::Done || item.path.exists());
    details
}

/// The same without a look at the disk.
fn describe_unchecked(item: &Item) -> Value {
    let mut details = json!({
        "id": item.id,
        "url": item.url,
        "finalUrl": item.url,
        "referrer": "",
        "filename": item.path.to_string_lossy(),
        "incognito": false,
        "danger": "safe",
        "mime": item.mime_type.as_deref().unwrap_or_default(),
        "startTime": time(item.started),
        "state": state(item),
        "paused": false,
        "canResume": false,
        "bytesReceived": item.received,
        "totalBytes": total(item),
        "fileSize": total(item),
        "exists": !item.is_removed,
    });
    if let Some(ended) = item.ended {
        details["endTime"] = json!(time(ended));
    }
    if let Some(error) = error(item) {
        details["error"] = json!(error);
    }
    if let Some((id, name)) = &item.extension {
        details["byExtensionId"] = json!(id);
        details["byExtensionName"] = json!(name);
    }
    details
}

fn state(item: &Item) -> &'static str {
    match item.state {
        State::Running => "in_progress",
        State::Done => "complete",
        State::Stopped | State::Failed(_) => "interrupted",
    }
}

fn error(item: &Item) -> Option<&'static str> {
    Some(match &item.state {
        State::Running | State::Done => return None,
        State::Stopped => "USER_CANCELED",
        State::Failed(Problem::DiskFull) => "FILE_NO_SPACE",
        State::Failed(Problem::NoAccess) => "FILE_ACCESS_DENIED",
        State::Failed(Problem::Unasked) => "FILE_BLOCKED",
        State::Failed(Problem::File(_)) => "FILE_FAILED",
        State::Failed(Problem::Network(_)) => "NETWORK_FAILED",
        State::Failed(Problem::Status(status)) => match status {
            401 | 407 => "SERVER_UNAUTHORIZED",
            403 => "SERVER_FORBIDDEN",
            404 | 410 => "SERVER_BAD_CONTENT",
            _ => "SERVER_FAILED",
        },
    })
}

/// -1 if it is not known.
fn total(item: &Item) -> i64 {
    let total = match item.state {
        State::Done => Some(item.received),
        _ => item.length,
    };
    total.map_or(-1, |total| total as i64)
}

/// As `toISOString` writes it: always with three digits after the point, because extensions and
/// `compare` put these texts in order.
fn time(time: SystemTime) -> String {
    let time = OffsetDateTime::from(time);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.millisecond()
    )
}

/// Those that `DownloadQuery` asks for, in its order.
fn search(mut items: Vec<Item>, query: &Value) -> Result<Vec<Item>, String> {
    let text = |key: &str| query[key].as_str();
    let regex = |key: &str| {
        text(key)
            .map(|regex| RegexBuilder::new(regex).case_insensitive(true).build())
            .transpose()
            .map_err(|_| format!("Invalid {key}."))
    };
    let (url_regex, name_regex) = (regex("urlRegex")?, regex("filenameRegex")?);
    let moment = |key: &str| {
        let Some(text) = text(key) else {
            return Ok(None);
        };
        let time = match text.parse::<i128>() {
            // Milliseconds are allowed too.
            Ok(time) => OffsetDateTime::from_unix_timestamp_nanos(time * 1_000_000).ok(),
            Err(_) => OffsetDateTime::parse(text, &Rfc3339).ok(),
        };
        time.map(|time| Some(SystemTime::from(time)))
            .ok_or(format!("Invalid {key}."))
    };
    let after = |time: Option<SystemTime>, limit| match limit {
        Some(limit) => time.is_some_and(|time| time > limit),
        None => true,
    };
    let before = |time: Option<SystemTime>, limit| match limit {
        Some(limit) => time.is_some_and(|time| time < limit),
        None => true,
    };
    let (started_after, started_before) = (moment("startedAfter")?, moment("startedBefore")?);
    let (ended_after, ended_before) = (moment("endedAfter")?, moment("endedBefore")?);
    let words: Vec<_> = (query["query"].as_array().into_iter().flatten())
        .filter_map(|word| Some(word.as_str()?.to_lowercase()))
        .collect();
    items.retain(|item| {
        let name = item.path.to_string_lossy();
        let place = format!("{} {name}", item.url).to_lowercase();
        let has_word = |word: &String| match word.strip_prefix('-') {
            Some(word) => !place.contains(word),
            None => place.contains(&**word),
        };
        words.iter().all(has_word)
            && url_regex.as_ref().is_none_or(|it| it.is_match(&item.url))
            && name_regex.as_ref().is_none_or(|it| it.is_match(&name))
            && after(Some(item.started), started_after)
            && before(Some(item.started), started_before)
            && after(item.ended, ended_after)
            && before(item.ended, ended_before)
            && {
                let details = describe(item);
                [
                    "id",
                    "url",
                    "finalUrl",
                    "filename",
                    "danger",
                    "mime",
                    "startTime",
                    "endTime",
                    "state",
                    "paused",
                    "error",
                    "bytesReceived",
                    "totalBytes",
                    "fileSize",
                    "exists",
                ]
                .iter()
                .all(|key| query[key].is_null() || query[key] == details[key])
            }
    });
    let orders = query["orderBy"].as_array().map_or(&[][..], Vec::as_slice);
    if !orders.is_empty() {
        let mut described: Vec<_> = items.into_iter().map(|it| (describe(&it), it)).collect();
        described.sort_by(|(a, _), (b, _)| {
            let by = |order: &Value| {
                let order = order.as_str().unwrap_or_default();
                match order.strip_prefix('-') {
                    Some(key) => compare(&b[key], &a[key]),
                    None => compare(&a[order], &b[order]),
                }
            };
            orders.iter().map(by).fold(Ordering::Equal, Ordering::then)
        });
        items = described.into_iter().map(|(_, item)| item).collect();
    }
    match query["limit"].as_u64() {
        Some(0) => {}
        Some(limit) => items.truncate(limit as usize),
        None => items.truncate(LIMIT),
    }
    Ok(items)
}

fn compare(a: &Value, b: &Value) -> Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        _ => a.as_str().cmp(&b.as_str()),
    }
}

/// What extensions know about the downloads.
#[derive(Default)]
pub struct Known {
    version: u64,
    items: Vec<Item>,
}

impl Known {
    /// The events for what has changed since the last time, with their arguments.
    pub fn update(&mut self, downloads: &Downloads) -> Vec<(&'static str, Value)> {
        let version = downloads.version();
        if version == self.version {
            return Vec::new();
        }
        self.version = version;
        let items = downloads.items();
        let old = std::mem::replace(&mut self.items, items);
        let mut events = Vec::new();
        for item in &old {
            if !self.items.iter().any(|other| other.id == item.id) {
                events.push(("onErased", json!([item.id])));
            }
        }
        for item in &self.items {
            let Some(old) = old.iter().find(|old| old.id == item.id) else {
                // It can be done already. Its end comes as a change all the same.
                let mut first = item.clone();
                if item.state != State::Running {
                    first.state = State::Running;
                    first.ended = None;
                }
                events.push(("onCreated", json!([describe_unchecked(&first)])));
                events.extend(change(&first, item));
                continue;
            };
            events.extend(change(old, item));
        }
        events
    }
}

fn change(old: &Item, new: &Item) -> Option<(&'static str, Value)> {
    let (old, new) = (describe_unchecked(old), describe_unchecked(new));
    let mut delta = json!({});
    for key in [
        "filename",
        "mime",
        "endTime",
        "state",
        "error",
        "totalBytes",
        "fileSize",
        "exists",
    ] {
        if old[key] == new[key] {
            continue;
        }
        delta[key] = json!({});
        for (name, value) in [("previous", &old[key]), ("current", &new[key])] {
            if !value.is_null() {
                delta[key][name] = value.clone();
            }
        }
    }
    if delta == json!({}) {
        return None;
    }
    delta["id"] = new["id"].clone();
    Some(("onChanged", json!([delta])))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn times_are_in_order_as_text() {
        let at = |milliseconds| time(UNIX_EPOCH + Duration::from_millis(milliseconds));
        assert_eq!(at(1_766_779_200_120), "2025-12-26T20:00:00.120Z");
        assert_eq!(at(1_766_779_200_000), "2025-12-26T20:00:00.000Z");
        let times: Vec<_> = (0..2000).map(|it| at(1_766_779_200_000 + it)).collect();
        assert!(times.is_sorted());
    }
}
