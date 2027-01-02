//! Pictures from OpenAI, as developers.openai.com/api/docs described them on 2027-01-01.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;

use crate::{Micros, Problem};

/// In dollars for a million tokens of text, and of the picture.
const PRICE_IN: u64 = 5;
const PRICE_OUT: u64 = 30;
/// A picture of this size and quality has about 1,760 tokens: 48 x 48 of them, and fewer for a small
/// picture. OpenAI does not promise that, so twice as many count until the real number is there.
const MOST_TOKENS_OUT: u64 = 4_000;
/// What the server may add to the words.
const ADDED_TOKENS: u64 = 1_000;
/// The file, which is less than 1 MB.
const LONGEST: usize = 6 << 20;

pub fn body(words: &str) -> Vec<u8> {
    let body = json!({
        "model": "gpt-image-2.6-flare",
        "prompt": words,
        "n": 1,
        "size": "1024x1024",
        "quality": "high",
        "complexity": "low",
        "background": "opaque",
        "output_format": "jpeg",
        "output_compression": 90,
        "moderation": "auto",
    });
    body.to_string().into_bytes()
}

pub fn highest_cost(body: usize) -> Micros {
    (body as u64 + ADDED_TOKENS) * PRICE_IN + MOST_TOKENS_OUT * PRICE_OUT
}

#[derive(Deserialize)]
struct Answer {
    data: Vec<Picture>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Picture {
    b64_json: String,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

/// Collects an answer, which comes in one piece.
#[derive(Default)]
pub struct Reader {
    answer: Vec<u8>,
}

impl Reader {
    /// An error ends it.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Problem> {
        if self.answer.len() + bytes.len() > LONGEST / 3 * 4 {
            return Err(Problem::Unusable);
        }
        self.answer.extend_from_slice(bytes);
        Ok(())
    }

    /// The file, and what it cost if the server says so.
    pub fn finish(&mut self) -> (Result<Vec<u8>, Problem>, Option<Micros>) {
        let Ok(answer) = serde_json::from_slice::<Answer>(&std::mem::take(&mut self.answer)) else {
            return (Err(Problem::Unusable), None);
        };
        let cost = answer.usage.map(|usage| {
            (usage.input_tokens.saturating_mul(PRICE_IN))
                .saturating_add(usage.output_tokens.saturating_mul(PRICE_OUT))
        });
        let file = match answer.data.as_slice() {
            [picture] => STANDARD.decode(&picture.b64_json).ok(),
            _ => None,
        };
        // The start of every JPEG file.
        let file = file.filter(|file| file.starts_with(&[0xff, 0xd8, 0xff]));
        (file.ok_or(Problem::Unusable), cost)
    }
}
