//! The Responses API of OpenAI, as developers.openai.com/api/docs described it on 2027-01-01.

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{ABOUT_PAGES, Ask, Header, Key, Model, Request};

fn headers(key: &Key) -> Vec<Header> {
    let header = |name, value: String, is_secret| Header {
        name,
        value: Zeroizing::new(value),
        is_secret,
    };
    vec![
        header("authorization", format!("Bearer {}", key.expose()), true),
        header("content-type", "application/json".into(), false),
        header("user-agent", "Sanderling".into(), false),
    ]
}

pub fn model_request(key: &Key, model: Model) -> Request {
    Request {
        host: key.provider().host(),
        body: None,
        path: format!("/v1/models/{}", model.id()),
        headers: headers(key),
    }
}

pub fn body(ask: &Ask, model: Model) -> Vec<u8> {
    let mut content = vec![json!({ "type": "input_text", "text": ask.words })];
    let mut instructions = ask.instructions.to_owned();
    if let Some(text) = ask.page_text {
        let text = format!("Text from a web page: {}", Value::from(text));
        content.push(json!({ "type": "input_text", "text": text }));
        instructions = format!("{instructions}\n\n{ABOUT_PAGES}");
    }
    let mut body = json!({
        "model": model.id(),
        "max_output_tokens": ask.longest_answer,
        "stream": true,
        // They would keep it for later questions otherwise.
        "store": false,
        // Named, as an account can have a dearer one as its usual one.
        "service_tier": if model.is_ultrafast() { "ultrafast" } else { "default" },
        "instructions": instructions,
        "reasoning": { "effort": "medium" },
        "input": [{ "role": "user", "content": content }],
    });
    if let Some(schema) = ask.schema {
        body["text"]["format"] =
            json!({ "type": "json_schema", "name": "answer", "strict": true, "schema": strict(schema) });
    }
    body.to_string().into_bytes()
}

pub fn draw_request(key: &Key, body: Vec<u8>) -> Request {
    Request {
        path: "/v1/images/generations".into(),
        ..request(key, body)
    }
}

pub fn request(key: &Key, body: Vec<u8>) -> Request {
    Request {
        host: key.provider().host(),
        body: Some(body),
        path: "/v1/responses".into(),
        headers: headers(key),
    }
}

/// OpenAI takes a schema only if every field is needed. So one that is not can be null instead, and
/// whoever reads the answer has to take that as missing.
fn strict(schema: &Value) -> Value {
    let Value::Object(fields) = schema else {
        return match schema {
            Value::Array(all) => all.iter().map(strict).collect(),
            other => other.clone(),
        };
    };
    let needed = fields.get("required").and_then(Value::as_array);
    let mut strict: serde_json::Map<_, _> =
        fields.iter().map(|(name, value)| (name.clone(), strict(value))).collect();
    if let Some(Value::Object(properties)) = strict.get_mut("properties") {
        let is_needed = |name: &str| needed.is_some_and(|all| all.iter().any(|one| one == name));
        for (name, value) in properties.iter_mut() {
            if !is_needed(name) {
                *value = json!({ "anyOf": [value.take(), { "type": "null" }] });
            }
        }
        let names: Vec<_> = properties.keys().cloned().collect();
        strict.insert("required".into(), names.into());
    }
    strict.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_is_needed_or_null() {
        let schema = json!({ "type": "object", "additionalProperties": false, "required": ["all"],
            "properties": { "all": { "type": "array", "items": { "type": "object",
                "properties": { "a": { "type": "string", "enum": ["x"] } } } } } });
        let strict = strict(&schema);
        assert_eq!(strict["properties"]["all"]["type"], "array");
        let one = &strict["properties"]["all"]["items"];
        assert_eq!(one["required"], json!(["a"]));
        assert_eq!(one["properties"]["a"]["anyOf"][0]["enum"], json!(["x"]));
        assert_eq!(one["properties"]["a"]["anyOf"][1]["type"], "null");
    }
}
