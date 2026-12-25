//! What an agent can ask for, as it is told.

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", tag = "tool", content = "arguments")]
pub enum Call {
    Open(Open),
    Read(Read),
    Click(Click),
    Fill(Fill),
    Press(Press),
    Scroll(Scroll),
    Go(Go),
    Tabs(Tabs),
    Wait(Wait),
    Screenshot(Screenshot),
    Evaluate(Evaluate),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub url: String,
    #[serde(default)]
    pub new_tab: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Read {
    pub part: Option<usize>,
    pub find: Option<String>,
    pub links: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Click {
    #[serde(deserialize_with = "number")]
    pub element: u64,
    #[serde(default)]
    pub how: How,
    pub dialog: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum How {
    #[default]
    Click,
    Double,
    Right,
    Hover,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fill {
    pub fields: Vec<Field>,
    #[serde(default)]
    pub submit: bool,
    pub dialog: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(deserialize_with = "number")]
    pub element: u64,
    pub value: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Press {
    pub key: String,
    pub dialog: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scroll {
    pub to: To,
    #[serde(default, deserialize_with = "maybe_number")]
    pub element: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum To {
    Down,
    Up,
    Top,
    Bottom,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Go {
    pub to: Direction,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Back,
    Forward,
    Reload,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tabs {
    pub switch_to: Option<usize>,
    pub close: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    pub text: Option<String>,
    #[serde(default)]
    pub gone: bool,
    pub seconds: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Screenshot {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluate {
    pub script: String,
}

/// Models often send numbers as text.
fn number<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    maybe_number(deserializer)?.ok_or_else(|| serde::de::Error::custom("the element is missing"))
}

fn maybe_number<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    let number = value.as_u64().or_else(|| value.as_str()?.trim().parse().ok());
    number.map(Some).ok_or_else(|| {
        serde::de::Error::custom("an element is the number behind it on the page, such as 12")
    })
}

impl Call {
    pub fn parse(name: &str, arguments: Value) -> Result<Self, String> {
        let arguments = if arguments.is_null() { json!({}) } else { arguments };
        serde_json::from_value(json!({ "tool": name, "arguments": arguments }))
            .map_err(|error| format!("These arguments do not fit: {error}"))
    }
}

pub fn has(name: &str) -> bool {
    list().iter().any(|tool| tool["name"] == name)
}

/// Kept short, because an agent has all of it in mind all the time.
pub fn list() -> Vec<Value> {
    let element = json!({ "type": "integer", "description": "Number of the element on the page" });
    let dialog = json!({
        "type": "string",
        "description": "Answer if the page asks \"are you sure?\" and the like: \"accept\", or the text it asks for. Without it, the answer is cancel."
    });
    let tool = |name: &str, title: &str, description: &str, is_reading: bool, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": { "title": title, "readOnlyHint": is_reading, "openWorldHint": true },
        })
    };
    vec![
        tool(
            "open",
            "Open a page",
            "Open a web address and get the page's text.",
            true,
            json!({
                "url": { "type": "string" },
                "new_tab": { "type": "boolean", "description": "Keep the current page open" },
            }),
            &["url"],
        ),
        tool(
            "read",
            "Read the page",
            "Get the text of the current page, or only the lines with some words.",
            true,
            json!({
                "part": { "type": "integer", "description": "Which part of a long page, from 1" },
                "find": { "type": "string", "description": "Only lines with this text, and those next to them" },
                "links": { "type": "boolean", "description": "Also show where links lead" },
            }),
            &[],
        ),
        tool(
            "click",
            "Click",
            "Click an element, and get what is new on the page.",
            false,
            json!({
                "element": element,
                "how": { "type": "string", "enum": ["click", "double", "right", "hover"] },
                "dialog": dialog,
            }),
            &["element"],
        ),
        tool(
            "fill",
            "Fill in a form",
            "Fill in one or more fields, replacing what they hold: text, the name of a choice, true or false for a checkbox, or a date such as 2026-12-31.",
            false,
            json!({
                "fields": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": { "element": element, "value": { "type": ["string", "boolean", "number"] } },
                        "required": ["element", "value"],
                    },
                },
                "submit": { "type": "boolean", "description": "Press Enter in the last field afterwards" },
                "dialog": dialog,
            }),
            &["fields"],
        ),
        tool(
            "press",
            "Press a key",
            "Press a key where the focus is, such as Enter, Escape, Tab, ArrowDown or Control+A.",
            false,
            json!({ "key": { "type": "string" }, "dialog": dialog }),
            &["key"],
        ),
        tool(
            "scroll",
            "Scroll",
            "Scroll the page, or the list that an element is in, to load more of it. Not needed only to read.",
            true,
            json!({
                "to": { "type": "string", "enum": ["down", "up", "top", "bottom"] },
                "element": element,
            }),
            &["to"],
        ),
        tool(
            "go",
            "Go back, forward or reload",
            "Go back or forward in the tab's history, or reload the page.",
            true,
            json!({ "to": { "type": "string", "enum": ["back", "forward", "reload"] } }),
            &["to"],
        ),
        tool(
            "tabs",
            "Tabs",
            "List the open tabs, and first switch to one or close one if asked.",
            true,
            json!({ "switch_to": { "type": "integer" }, "close": { "type": "integer" } }),
            &[],
        ),
        tool(
            "wait",
            "Wait",
            "Wait until some text is on the page, or is gone, or only for a time.",
            true,
            json!({
                "text": { "type": "string" },
                "gone": { "type": "boolean" },
                "seconds": { "type": "number", "description": "At most this long, up to 60. 10 if left out" },
            }),
            &[],
        ),
        tool(
            "screenshot",
            "Take a picture",
            "Get a picture of the visible part of the page. For how things look; use `read` for what they say.",
            true,
            json!({}),
            &[],
        ),
        tool(
            "evaluate",
            "Run JavaScript",
            "Run JavaScript in the page and get the value of the last expression. Promises are not waited for.",
            false,
            json!({ "script": { "type": "string" } }),
            &["script"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_understood() {
        for tool in list() {
            let name = tool["name"].as_str().unwrap();
            // The arguments that it says it needs, with something in each.
            let arguments: serde_json::Map<_, _> = tool["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|key| {
                    let key = key.as_str().unwrap();
                    let property = &tool["inputSchema"]["properties"][key];
                    let value = match property["type"].as_str().unwrap() {
                        "integer" => json!(1),
                        "array" => json!([{ "element": "2", "value": true }]),
                        _ => property["enum"].get(0).cloned().unwrap_or(json!("text")),
                    };
                    (key.to_owned(), value)
                })
                .collect();
            Call::parse(name, arguments.into()).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }

    #[test]
    fn mistakes_are_explained() {
        let error = Call::parse("click", json!({ "element": "Sign in" })).unwrap_err();
        assert!(error.contains("such as 12"), "{error}");
        let error = Call::parse("open", json!({})).unwrap_err();
        assert!(error.contains("url"), "{error}");
    }
}
