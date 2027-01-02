//! Reads the stream of an answer, from any of the providers. They all send events as JSON.

use serde_json::Value;

use crate::Problem;

/// A line of the stream, and the whole answer.
const LONGEST_LINE: usize = 1 << 20;
const LONGEST_ANSWER: usize = 1 << 19;

pub fn problem(status: u16) -> Problem {
    match status {
        401 => Problem::KeyRefused,
        status => Problem::Status(status),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
}

/// Reads the stream of an answer.
#[derive(Default)]
pub struct Reader {
    line: Vec<u8>,
    text: String,
    usage: Usage,
    /// Once the numbers in `usage` are the last ones.
    stop: Option<String>,
    is_refused: bool,
    result: Option<Result<String, Problem>>,
}

impl Reader {
    /// Returns whether there is more of the answer than before.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        let before = self.text.len();
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.result.is_some() {
                break;
            }
            if self.line.len() + part.len() > LONGEST_LINE {
                self.result = Some(Err(Problem::Unusable));
                break;
            }
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                self.read_line(&line);
            }
        }
        self.text.len() > before
    }

    pub fn length(&self) -> usize {
        self.text.chars().count()
    }

    /// The whole answer, or why there is none. None while it is not over.
    pub fn take_result(&mut self) -> Option<Result<String, Problem>> {
        self.result.take()
    }

    /// None as long as the server has not said all of it.
    pub fn usage(&self) -> Option<Usage> {
        self.stop.as_ref().map(|_| self.usage)
    }

    fn read_line(&mut self, line: &[u8]) {
        // The names of events are in the data too.
        let Some(data) = line.strip_prefix(b"data:") else {
            return;
        };
        let Ok(event) = serde_json::from_slice::<Value>(data.trim_ascii()) else {
            self.result = Some(Err(Problem::Unusable));
            return;
        };
        match event["type"].as_str() {
            Some("message_start") => self.count(&event["message"]["usage"]),
            // The answer is the last text.
            Some("content_block_start") if event["content_block"]["type"] == "text" => {
                self.text.clear();
            }
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                self.add(&event["delta"]["text"]);
            }
            Some("message_delta") => {
                self.count(&event["usage"]);
                if let Some(stop) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(stop.to_owned());
                }
            }
            Some("message_stop") => {
                self.result = Some(match self.stop.as_deref() {
                    Some("end_turn") if !self.text.is_empty() => Ok(std::mem::take(&mut self.text)),
                    Some("refusal") => Err(Problem::Refused),
                    Some("max_tokens") => Err(Problem::CutOff),
                    _ => Err(Problem::Unusable),
                });
            }
            Some("error") => {
                self.result = Some(Err(
                    match event["error"]["type"].as_str().or(event["code"].as_str()) {
                        Some("overloaded_error") => Problem::Status(529),
                        Some("rate_limit_error" | "rate_limit_exceeded") => Problem::Status(429),
                        _ => Problem::Status(500),
                    },
                ));
            }
            Some(kind) if kind.starts_with("response.") => self.read_response(kind, &event),
            _ => {}
        }
    }

    /// The events of OpenAI.
    fn read_response(&mut self, kind: &str, event: &Value) {
        let response = &event["response"];
        match kind {
            // The answer is the last message.
            "response.output_item.added" if event["item"]["type"] == "message" => self.text.clear(),
            "response.output_text.delta" => self.add(&event["delta"]),
            "response.refusal.delta" | "response.refusal.done" => self.is_refused = true,
            "response.completed" => {
                self.count_response(&response["usage"]);
                self.result = Some(match self.is_refused {
                    true => Err(Problem::Refused),
                    false if self.text.is_empty() => Err(Problem::Unusable),
                    false => Ok(std::mem::take(&mut self.text)),
                });
            }
            "response.incomplete" => {
                self.count_response(&response["usage"]);
                let reason = response["incomplete_details"]["reason"].as_str();
                self.result = Some(Err(match reason {
                    Some("content_filter") => Problem::Refused,
                    _ => Problem::CutOff,
                }));
            }
            "response.failed" => {
                self.count_response(&response["usage"]);
                self.result = Some(Err(match response["error"]["code"].as_str() {
                    Some("rate_limit_exceeded") => Problem::Status(429),
                    _ => Problem::Status(500),
                }));
            }
            _ => {}
        }
    }

    fn add(&mut self, text: &Value) {
        let text = text.as_str().unwrap_or_default();
        if self.text.len() + text.len() > LONGEST_ANSWER {
            self.result = Some(Err(Problem::Unusable));
            return;
        }
        self.text.push_str(text);
    }

    fn count_response(&mut self, usage: &Value) {
        let (Some(tokens_in), Some(tokens_out)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) else {
            return;
        };
        // What is put into their cache costs a quarter more.
        let written = usage["input_tokens_details"]["cache_write_tokens"]
            .as_u64()
            .unwrap_or(0);
        self.usage = Usage {
            tokens_in: tokens_in + written.div_ceil(4),
            tokens_out,
        };
        self.stop = Some(String::new());
    }

    /// The numbers are sums, and the later ones are right.
    fn count(&mut self, usage: &Value) {
        let parts = [
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ];
        if usage["input_tokens"].is_u64() {
            self.usage.tokens_in = parts.iter().filter_map(|name| usage[name].as_u64()).sum();
        }
        if let Some(count) = usage["output_tokens"].as_u64() {
            self.usage.tokens_out = count;
        }
    }
}
