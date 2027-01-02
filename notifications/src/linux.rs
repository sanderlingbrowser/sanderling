//! Through the desktop's own service.
//!
//! <https://specifications.freedesktop.org/notification-spec/latest/>

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{StructureBuilder, Value};
use zbus::{MatchRule, Message};

use crate::{App, Event, Notice, Picture, Tell};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What the key of a click on the notification itself is. The specification says so.
const DEFAULT: &str = "default";

/// Why one is gone.
const EXPIRED: u32 = 1;
const DISMISSED: u32 = 2;

/// Our numbers by those of the desktop.
type Shown = Arc<Mutex<HashMap<u32, u64>>>;

pub struct System {
    app: App,
    connection: Connection,
    shown: Shown,
    has_markup: bool,
    has_actions: bool,
}

fn lock(shown: &Shown) -> std::sync::MutexGuard<'_, HashMap<u32, u64>> {
    shown.lock().unwrap_or_else(PoisonError::into_inner)
}

impl System {
    pub fn new(app: &App, tell: &Tell) -> zbus::Result<Self> {
        let connection = Connection::session()?;
        // This also starts the service, if the desktop has one that is not running.
        let answer = call(&connection, "GetCapabilities", &())?;
        let capabilities: Vec<String> = answer.body().deserialize()?;
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(NAME)?
            .path(PATH)?
            .interface(NAME)?
            .build();
        let signals = MessageIterator::for_match_rule(rule, &connection, None)?;
        let shown = Shown::default();
        let (own, tell) = (shown.clone(), tell.clone());
        // Ends with the connection.
        thread::Builder::new()
            .name("NotificationSignals".into())
            .spawn(move || {
                for signal in signals.map_while(Result::ok) {
                    if let Some(event) = read(&signal, &own) {
                        tell(event);
                    }
                }
            })
            .map_err(|error| zbus::Error::InputOutput(Arc::new(error)))?;
        Ok(Self {
            app: app.clone(),
            has_markup: has("body-markup"),
            has_actions: has("actions"),
            connection,
            shown,
        })
    }

    pub fn show(&mut self, notice: Notice) -> zbus::Result<()> {
        let body = self.body(&notice);
        let buttons: Vec<String> = (0..notice.buttons.len()).map(|index| index.to_string()).collect();
        let mut actions = Vec::new();
        if self.has_actions {
            actions.extend([DEFAULT, "Open"]);
            for (key, label) in buttons.iter().zip(&notice.buttons) {
                actions.extend([key.as_str(), label]);
            }
        }
        let mut hints = HashMap::from([
            ("desktop-entry", Value::from(self.app.id.as_str())),
            // Not one for which the desktop disturbs somebody who wants none.
            ("urgency", Value::from(1u8)),
        ]);
        if notice.is_silent {
            hints.insert("suppress-sound", Value::from(true));
        }
        // There is only one place for a picture.
        if let Some(picture) = notice.icon.or(notice.image) {
            hints.insert("image-data", picture_value(picture)?);
        }
        // -1 leaves it to the desktop.
        let time = if notice.stays { 0i32 } else { -1 };
        // Until this is over, the other thread waits with what it hears about it.
        let mut shown = lock(&self.shown);
        let before = shown.iter().find(|(_, id)| **id == notice.id).map_or(0, |(number, _)| *number);
        let arguments =
            (&self.app.name, before, &self.app.id, &notice.title, body, actions, hints, time);
        let answer = call(&self.connection, "Notify", &arguments)?;
        let number: u32 = answer.body().deserialize()?;
        shown.remove(&before);
        shown.insert(number, notice.id);
        Ok(())
    }

    /// Who it is from comes first, as the desktop may cut off the end.
    fn body(&self, notice: &Notice) -> String {
        let text = match notice.body.is_empty() {
            true => notice.source.clone(),
            false => format!("{}\n{}", notice.source, notice.body),
        };
        if self.has_markup { escape(&text) } else { text }
    }

    pub fn close(&mut self, id: u64) {
        let mut shown = lock(&self.shown);
        let number = shown.iter().find(|(_, other)| **other == id).map(|(number, _)| *number);
        if let Some(number) = number {
            // First, so that nothing is told about it.
            shown.remove(&number);
            drop(shown);
            // It may just have gone.
            let _ = call(&self.connection, "CloseNotification", &(number,));
        }
    }

    pub fn close_all(&mut self) {
        let all: Vec<u32> = lock(&self.shown).drain().map(|(number, _)| number).collect();
        for number in all {
            let _ = call(&self.connection, "CloseNotification", &(number,));
        }
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // Ends the other thread, which has the rest of it.
        let _ = self.connection.clone().close();
    }
}

fn call<B>(connection: &Connection, method: &str, arguments: &B) -> zbus::Result<Message>
where
    B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
{
    connection.call_method(Some(NAME), PATH, Some(NAME), method, arguments)
}

fn read(signal: &Message, shown: &Shown) -> Option<Event> {
    let header = signal.header();
    let body = signal.body();
    match header.member()?.as_str() {
        "ActionInvoked" => {
            let (number, key): (u32, String) = body.deserialize().ok()?;
            // The signal that it is closed follows. Nobody needs it then.
            let id = lock(shown).remove(&number)?;
            let button = match key.as_str() {
                DEFAULT => None,
                key => Some(key.parse().ok()?),
            };
            Some(Event::Clicked(id, button))
        }
        "NotificationClosed" => {
            let (number, reason): (u32, u32) = body.deserialize().ok()?;
            // Some desktops keep it in a list after that, where a click still counts.
            if reason == EXPIRED {
                let id = *lock(shown).get(&number)?;
                return Some(Event::Closed { id, by_user: false });
            }
            let id = lock(shown).remove(&number)?;
            Some(Event::Closed { id, by_user: reason == DISMISSED })
        }
        _ => None,
    }
}

fn picture_value(picture: Picture) -> zbus::Result<Value<'static>> {
    let (width, height) = (picture.width as i32, picture.height as i32);
    let structure = StructureBuilder::new()
        .add_field(width)
        .add_field(height)
        .add_field(width * 4)
        // Whether it has alpha, how many bits a colour has, and how many there are.
        .add_field(true)
        .add_field(8i32)
        .add_field(4i32)
        .add_field(picture.pixels)
        .build()?;
    Ok(Value::from(structure))
}

/// The text is the site's. Nothing in it may become a link or a picture.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            letter => escaped.push(letter),
        }
    }
    escaped
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_cannot_write_markup() {
        assert_eq!(
            escape(r#"<a href="https://a.test">&amp;</a>"#),
            r#"&lt;a href="https://a.test"&gt;&amp;amp;&lt;/a&gt;"#
        );
    }
}
