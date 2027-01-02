//! Added for Sanderling: answers WebDriver commands for a browser that has no server of its own.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crossbeam_channel::Sender;
use embedder_traits::{EventLoopWaker, WebDriverCommandMsg};
use http::Method;
use serde_json::{Value, json};
use servo_base::id::{BrowsingContextId, WebViewId};
use servo_config::prefs::Preferences;
use webdriver::Parameters;
use webdriver::capabilities::CapabilitiesMatching;
use webdriver::command::{NewSessionParameters, WebDriverMessage};
use webdriver::error::{ErrorStatus, WebDriverError, WebDriverResult};
use webdriver::httpapi::{Route, standard_routes};
use webdriver::response::WebDriverResponse;

use crate::capabilities::ServoCapabilities;
use crate::{Handler, ServoExtensionRoute};

/// How the browser introduces itself.
#[derive(Clone, Debug)]
pub struct Browser {
    pub name: String,
    pub version: String,
    /// Whether it was started so that it does not check certificates.
    pub accepts_insecure_certificates: bool,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            name: "servo".into(),
            version: "0.0.1".into(),
            accepts_insecure_certificates: false,
        }
    }
}

/// An answer for HTTP.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub body: String,
}

impl Answer {
    /// An error that WebDriver has no name for.
    pub fn unknown(message: &str) -> Self {
        Self::failure(&WebDriverError::new(
            ErrorStatus::UnknownError,
            message.to_owned(),
        ))
    }

    /// `kind` is one of WebDriver's names for errors.
    fn failure(error: &WebDriverError) -> Self {
        Self {
            status: error.http_status().as_u16(),
            body: serde_json::to_string(error).unwrap_or_default(),
        }
    }
}

impl From<WebDriverResult<WebDriverResponse>> for Answer {
    fn from(result: WebDriverResult<WebDriverResponse>) -> Self {
        match result {
            Ok(response) => match serde_json::to_string(&response) {
                Ok(body) => Self { status: 200, body },
                Err(error) => Self::failure(&error.into()),
            },
            Err(error) => Self::failure(&error),
        }
    }
}

/// Which capabilities a new session would have, for what has to be known before a browser starts.
pub fn start_options(body: &str, browser: &Browser) -> Result<Value, Answer> {
    let parameters: NewSessionParameters =
        serde_json::from_str(body).map_err(|error| Answer::failure(&error.into()))?;
    let browser = Browser {
        accepts_insecure_certificates: true,
        ..browser.clone()
    };
    let matched = parameters.match_browser(&mut ServoCapabilities::new(&browser));
    match matched.map_err(|error| Answer::failure(&error))? {
        Some(capabilities) => Ok(json!(capabilities)),
        None => Err(Answer::failure(&WebDriverError::new(
            ErrorStatus::SessionNotCreated,
            "this browser does not have the capabilities that were asked for",
        ))),
    }
}

/// Does what commands ask for, one at a time.
pub struct Driver {
    handler: Handler,
    routes: Vec<(Method, &'static str, Route<ServoExtensionRoute>)>,
    /// The elements that were given out, and in which frame or page each of them is.
    elements: HashMap<String, BrowsingContextId>,
}

impl Driver {
    pub fn new(
        embedder_sender: Sender<WebDriverCommandMsg>,
        event_loop_waker: Box<dyn EventLoopWaker>,
        browser: Browser,
    ) -> Self {
        // Without the extensions of Servo, which can change all preferences.
        let mut handler =
            Handler::new(embedder_sender, event_loop_waker, Preferences::default());
        handler.browser = browser;
        Self {
            handler,
            routes: standard_routes(),
            elements: HashMap::new(),
        }
    }

    pub fn answer(&mut self, method: &str, path: &str, body: &str) -> Answer {
        let found = self
            .routes
            .iter()
            .filter_map(|(allowed, pattern, route)| {
                parameters_in(path, pattern).map(|parameters| (allowed, route, parameters))
            })
            .collect::<Vec<_>>();
        let Some((method, route, parameters)) = found
            .iter()
            .find(|(allowed, ..)| allowed.as_str() == method)
        else {
            let status = match found.is_empty() {
                true => ErrorStatus::UnknownCommand,
                false => ErrorStatus::UnknownMethod,
            };
            return Answer::failure(&WebDriverError::new(status, format!("Command not found: {method} {path}")));
        };
        let named_in_path = ["elementId", "shadowId"]
            .iter()
            .find_map(|name| parameters.get(*name).cloned());
        let needs_body = **method == Method::POST;
        let message =
            WebDriverMessage::from_http((*route).clone(), parameters, body, needs_body);
        let handler = &mut self.handler;
        // An error in one command is no reason to lose the session.
        let run = AssertUnwindSafe(move || message.and_then(|message| handler.run(message)));
        let result = catch_unwind(run).unwrap_or_else(|_| {
                Err(WebDriverError::new(
                    ErrorStatus::UnknownError,
                    "this command failed because of a mistake in the browser",
                ))
            });
        let place = self.handler.browsing_context_id().ok();
        match result {
            Err(mut error) => {
                let missing = match error.error {
                    ErrorStatus::NoSuchElement => Some(ErrorStatus::StaleElementReference),
                    ErrorStatus::NoSuchShadowRoot => Some(ErrorStatus::DetachedShadowRoot),
                    _ => None,
                };
                // The page that knew the element may be gone together with its process, and then
                // nobody says that there was one. Programs wait for exactly that.
                if let Some(status) = missing {
                    let mut named: Vec<_> = named_in_path.into_iter().collect();
                    if let Ok(body) = serde_json::from_str(body) {
                        elements_in(&body, &mut named);
                    }
                    let was_there = |name: &String| {
                        place.is_some() && self.elements.get(name).copied() == place
                    };
                    if named.iter().any(|name| {
                        was_there(name) && !self.handler.knows_element(name)
                    }) {
                        error.error = status;
                    }
                }
                Answer::failure(&error)
            },
            Ok(response) => {
                let answer = Answer::from(Ok(response));
                if let Some(place) = place {
                    note_elements(&answer.body, |name| {
                        self.elements.insert(name.into(), place);
                    });
                }
                answer
            },
        }
    }

    /// The page that commands are for.
    pub fn page(&self) -> Option<WebViewId> {
        self.handler.session.as_ref()?.current_webview_id()
    }

    /// Whether there is a session. It also ends with its last window.
    pub fn has_session(&self) -> bool {
        self.handler.session.is_some()
    }
}

/// How WebDriver marks elements and shadow roots in what it sends and gets.
const ELEMENT_KEYS: [&str; 2] = [
    "element-6066-11e4-a52e-4f735466cecf",
    "shadow-6066-11e4-a52e-4f735466cecf",
];

fn elements_in(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(values) => values.iter().for_each(|value| elements_in(value, found)),
        Value::Object(values) => {
            for (key, value) in values {
                match value {
                    Value::String(name) if ELEMENT_KEYS.contains(&key.as_str()) => {
                        found.push(name.clone());
                    },
                    value => elements_in(value, found),
                }
            }
        },
        _ => {},
    }
}

/// Without reading all of it as JSON, as an answer can be a large picture. What a page says cannot
/// look the same, because its quotation marks are escaped.
fn note_elements(body: &str, mut note: impl FnMut(&str)) {
    for key in ELEMENT_KEYS {
        for (place, _) in body.match_indices(key) {
            let after = body[place + key.len()..].strip_prefix("\":\"");
            if let Some((name, _)) = after.and_then(|after| after.split_once('"')) {
                note(name);
            }
        }
    }
}

/// What stands for the names in braces of `pattern`, if `path` fits.
fn parameters_in(path: &str, pattern: &str) -> Option<Parameters> {
    let mut parameters = Parameters::new();
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    for expected in pattern.split('/').filter(|part| !part.is_empty()) {
        let part = parts.next()?;
        match expected
            .strip_prefix('{')
            .and_then(|name| name.strip_suffix('}'))
        {
            Some(name) => {
                parameters.insert(name.into(), unescape(part));
            },
            None if part == expected => {},
            None => return None,
        }
    }
    parts.next().is_none().then_some(parameters)
}

/// Names of attributes and cookies can come with `%20` and the like.
fn unescape(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let hex = |digit: u8| (digit as char).to_digit(16);
        match (first, after) {
            (b'%', [high, low, after @ ..]) if hex(*high).is_some() && hex(*low).is_some() => {
                bytes.push((hex(*high).unwrap_or(0) * 16 + hex(*low).unwrap_or(0)) as u8);
                rest = after;
            },
            _ => {
                bytes.push(*first);
                rest = after;
            },
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_are_noted() {
        let mut found = Vec::new();
        let body = r#"{"value":[{"element-6066-11e4-a52e-4f735466cecf":"a"},"{\"shadow-6066-11e4-a52e-4f735466cecf\":\"b\"}"]}"#;
        note_elements(body, |name| found.push(name.to_owned()));
        assert_eq!(found, ["a"]);
        found.clear();
        elements_in(&serde_json::from_str(body).unwrap(), &mut found);
        assert_eq!(found, ["a"]);
    }

    #[test]
    fn paths_fit_patterns() {
        let pattern = "/session/{sessionId}/element/{elementId}/attribute/{name}";
        let found = parameters_in("/session/a/element/b/attribute/data%2dx", pattern).unwrap();
        assert_eq!(found["sessionId"], "a");
        assert_eq!(found["name"], "data-x");
        assert!(parameters_in("/session/a/element/b/attribute", pattern).is_none());
        assert!(parameters_in("/session/a/element/b/attribute/c/d", pattern).is_none());
        assert_eq!(unescape("50%"), "50%");
        assert_eq!(unescape("%zz%41"), "%zzA");
    }
}
