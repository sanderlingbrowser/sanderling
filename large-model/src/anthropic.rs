//! The Messages API of Anthropic, as platform.claude.com/docs described it on 2027-01-01.

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{ABOUT_PAGES, Ask, Header, Key, Model, Request};

const VERSION: &str = "2026-10-21";

fn headers(key: &Key) -> Vec<Header> {
    let header = |name, value: &str, is_secret| Header {
        name,
        value: Zeroizing::new(value.to_owned()),
        is_secret,
    };
    vec![
        header("x-api-key", key.expose(), true),
        header("anthropic-version", VERSION, false),
        header("content-type", "application/json", false),
        header("user-agent", "Sanderling", false),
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
    let mut content = vec![json!({ "type": "text", "text": ask.words })];
    let mut system = ask.instructions.to_owned();
    if let Some(text) = ask.page_text {
        let text = format!("Text from a web page: {}", Value::from(text));
        content.push(json!({ "type": "text", "text": text }));
        system = format!("{system}\n\n{ABOUT_PAGES}");
    }
    let mut output = json!({ "effort": "medium" });
    if let Some(schema) = ask.schema {
        output["format"] = json!({ "type": "json_schema", "schema": schema });
    }
    // Without a model to fall back to: a refusal is an answer that we want to respect.
    let body = json!({
        "model": model.id(),
        "max_tokens": ask.longest_answer,
        "stream": true,
        "system": system,
        "output_config": output,
        "messages": [{ "role": "user", "content": content }],
    });
    body.to_string().into_bytes()
}

pub fn request(key: &Key, body: Vec<u8>) -> Request {
    Request {
        host: key.provider().host(),
        body: Some(body),
        path: "/v1/messages".into(),
        headers: headers(key),
    }
}
