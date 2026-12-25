//! `chrome.notifications`: messages that extensions show over a corner of the window.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::manifest::{Extension, resolve};

/// How long one shows that does not ask to stay.
const LIFETIME: Duration = Duration::from_secs(8);
/// Of one extension. The oldest makes room for a new one.
const MOST: usize = 10;
const MOST_BUTTONS: usize = 2;
/// In characters.
const LONGEST_TEXT: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    pub extension_id: String,
    pub id: String,
    /// The extension's name.
    pub source: String,
    pub title: String,
    pub message: String,
    /// Smaller, under the message.
    pub context: String,
    pub icon: Option<Icon>,
    /// From 0 to 100.
    pub progress: Option<u8>,
    pub buttons: Vec<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Icon {
    File(PathBuf),
    /// A picture in base64.
    Data(String),
}

/// The notifications of one extension, the oldest first.
#[derive(Default)]
pub struct Notifications {
    shown: Vec<Shown>,
    last_number: u64,
}

struct Shown {
    /// As the extension wrote it.
    options: Map<String, Value>,
    notification: Rc<Notification>,
    until: Option<Instant>,
}

/// What a call has done.
pub struct Done {
    pub answer: Value,
    /// The ids of those that are gone.
    pub closed: Vec<String>,
}

impl Notifications {
    pub fn all(&self) -> impl Iterator<Item = Rc<Notification>> {
        self.shown.iter().map(|shown| shown.notification.clone())
    }

    /// Carries out `chrome.notifications.{name}(...args)`.
    pub fn call(
        &mut self,
        extension: &Extension,
        name: &str,
        args: &[Value],
    ) -> Result<Done, String> {
        let mut closed = Vec::new();
        let id = args.first().and_then(Value::as_str).unwrap_or_default();
        let answer = match name {
            "create" => {
                let options = args.iter().find_map(Value::as_object);
                let options = options.ok_or("The options must be an object.")?;
                for needed in ["type", "iconUrl", "title", "message"] {
                    if !options.get(needed).is_some_and(Value::is_string) {
                        return Err("Some of the required properties are missing: type, iconUrl, title and message.".into());
                    }
                }
                let id = if id.is_empty() {
                    self.last_number += 1;
                    format!("notification-{}", self.last_number)
                } else {
                    id.to_owned()
                };
                let shown = show(extension, &id, options.clone());
                self.shown.retain(|other| other.notification.id != id);
                if self.shown.len() == MOST {
                    closed.push(self.shown.remove(0).notification.id.clone());
                }
                self.shown.push(shown);
                json!(id)
            }
            "update" => {
                let changes = args.get(1).and_then(Value::as_object);
                let old = self
                    .shown
                    .iter_mut()
                    .find(|shown| shown.notification.id == id);
                match (old, changes) {
                    (Some(old), Some(changes)) => {
                        let mut options = old.options.clone();
                        options.extend(changes.clone());
                        *old = show(extension, id, options);
                        json!(true)
                    }
                    _ => json!(false),
                }
            }
            "clear" => {
                let was_there = self.remove(id);
                if was_there {
                    closed.push(id.to_owned());
                }
                json!(was_there)
            }
            "getAll" => self
                .shown
                .iter()
                .map(|shown| (shown.notification.id.clone(), json!(true)))
                .collect::<Map<_, _>>()
                .into(),
            "getPermissionLevel" => json!("granted"),
            _ => return Err(format!("There is no notifications.{name}.")),
        };
        Ok(Done { answer, closed })
    }

    /// Returns whether it was there.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.shown.len();
        self.shown.retain(|shown| shown.notification.id != id);
        self.shown.len() < before
    }

    /// Takes away those whose time is over, and returns their ids and when to call this again.
    pub fn tick(&mut self, now: Instant) -> (Vec<String>, Option<Instant>) {
        let is_over = |shown: &mut Shown| shown.until.is_some_and(|until| until <= now);
        let over = self.shown.extract_if(.., is_over);
        let closed = over.map(|shown| shown.notification.id.clone()).collect();
        let next = self.shown.iter().filter_map(|shown| shown.until).min();
        (closed, next)
    }
}

fn show(extension: &Extension, id: &str, options: Map<String, Value>) -> Shown {
    let get = |key: &str| options.get(key).filter(|value| !value.is_null());
    let short = |text: &str| text.chars().take(LONGEST_TEXT).collect::<String>();
    let text = |key: &str| short(get(key).and_then(Value::as_str).unwrap_or_default());
    let list = |key: &str| get(key).and_then(Value::as_array).into_iter().flatten();
    let kind = text("type");
    let mut message = text("message");
    if kind == "list" {
        let line = |item: &Value| {
            let part = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
            format!("{}  {}", part("title"), part("message"))
        };
        let lines: Vec<String> = list("items").map(line).collect();
        message = short(&lines.join("\n"));
    }
    let icon = get("iconUrl").and_then(Value::as_str);
    let notification = Notification {
        extension_id: extension.id.clone(),
        id: id.to_owned(),
        source: extension.name.clone(),
        title: text("title"),
        message,
        context: text("contextMessage"),
        icon: icon.and_then(|icon| read_icon(extension, icon)),
        progress: get("progress")
            .filter(|_| kind == "progress")
            .and_then(Value::as_f64)
            .map(|progress| progress.clamp(0.0, 100.0) as u8),
        buttons: list("buttons")
            .take(MOST_BUTTONS)
            .map(|button| short(button["title"].as_str().unwrap_or_default()))
            .collect(),
    };
    let stays = get("requireInteraction") == Some(&Value::Bool(true));
    Shown {
        options,
        notification: Rc::new(notification),
        until: (!stays).then(|| Instant::now() + LIFETIME),
    }
}

/// Only the extension's own files, and pictures that it has made itself.
fn read_icon(extension: &Extension, address: &str) -> Option<Icon> {
    if let Some(data) = address.strip_prefix("data:") {
        let (kind, data) = data.split_once(',')?;
        return kind
            .ends_with(";base64")
            .then(|| Icon::Data(data.to_owned()));
    }
    let own = format!("chrome-extension://{}/", extension.id);
    let path = match address.strip_prefix(&own) {
        Some(path) => path,
        None if address.contains("://") => return None,
        None => address.trim_start_matches('/'),
    };
    resolve(&extension.folder, path).ok().map(Icon::File)
}
