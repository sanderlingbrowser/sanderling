//! Who answers, and with which models.

use serde::{Deserialize, Serialize};

use crate::{Ask, Key, Micros, Request, anthropic, openai};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Anthropic,
    OpenAi,
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Anthropic, Self::OpenAi];

    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
        }
    }

    /// The only server that gets its key.
    pub fn host(self) -> &'static str {
        match self {
            Self::Anthropic => "api.anthropic.com",
            Self::OpenAi => "api.openai.com",
        }
    }

    /// The model that a new key is used for.
    pub fn usual_model(self) -> Model {
        match self {
            Self::Anthropic => Model::Opus,
            Self::OpenAi => Model::Astra,
        }
    }

    pub(crate) fn body(self, ask: &Ask, model: Model) -> Vec<u8> {
        match self {
            Self::Anthropic => anthropic::body(ask, model),
            Self::OpenAi => openai::body(ask, model),
        }
    }

    pub(crate) fn request(self, key: &Key, body: Vec<u8>) -> Request {
        match self {
            Self::Anthropic => anthropic::request(key, body),
            Self::OpenAi => openai::request(key, body),
        }
    }

    pub(crate) fn model_request(self, key: &Key) -> Request {
        match self {
            Self::Anthropic => anthropic::model_request(key, self.usual_model()),
            Self::OpenAi => openai::model_request(key, self.usual_model()),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Model {
    #[serde(rename = "claude-opus-5-6")]
    Opus,
    #[serde(rename = "claude-sonnet-5-6")]
    Sonnet,
    #[serde(rename = "claude-haiku-5-5")]
    Haiku,
    #[serde(rename = "gpt-6.3-astra")]
    Astra,
    #[serde(rename = "gpt-6.2-sol")]
    Sol,
    /// Costs several times as much, so it is only for comparing.
    #[serde(rename = "gpt-6.2-astra ultrafast")]
    AstraUltrafast,
}

impl Model {
    pub const ALL: [Self; 6] = [
        Self::Opus,
        Self::Sonnet,
        Self::Haiku,
        Self::Astra,
        Self::Sol,
        Self::AstraUltrafast,
    ];

    pub fn provider(self) -> Provider {
        match self {
            Self::Opus | Self::Sonnet | Self::Haiku => Provider::Anthropic,
            Self::Astra | Self::Sol | Self::AstraUltrafast => Provider::OpenAi,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Opus => "claude-opus-5-6",
            Self::Sonnet => "claude-sonnet-5-6",
            Self::Haiku => "claude-haiku-5-5",
            Self::Astra => "gpt-6.3-astra",
            Self::Sol => "gpt-6.2-sol",
            Self::AstraUltrafast => "gpt-6.2-astra",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Opus => "Claude Opus 5.6",
            Self::Sonnet => "Claude Sonnet 5.6",
            Self::Haiku => "Claude Haiku 5.5",
            Self::Astra => "GPT-6.3 Astra",
            Self::Sol => "GPT-6.2 Sol",
            Self::AstraUltrafast => "GPT-6.2 Astra Ultrafast",
        }
    }

    pub(crate) fn is_ultrafast(self) -> bool {
        self == Self::AstraUltrafast
    }

    /// For a thousand tokens in and out, on 2027-01-01, from platform.claude.com/docs/en/about-claude/
    /// pricing and developers.openai.com/api/docs/pricing. Haiku costs more from 100,000 tokens on, and
    /// GPT from 272,000, which [`MOST_TEXT`](crate::MOST_TEXT) rules out. `month` is such as "2027-01".
    fn prices(self, month: &str) -> (Micros, Micros) {
        match self {
            Self::Opus => (4_000, 20_000),
            Self::Sonnet => (2_000, 10_000),
            Self::Haiku => (100, 500),
            Self::Astra => (8_000, 40_000),
            Self::Sol => (2_000, 10_000),
            // Three times the usual price until the end of February, then six times.
            Self::AstraUltrafast if month < "2027-03" => (24_000, 120_000),
            Self::AstraUltrafast => (48_000, 240_000),
        }
    }

    pub(crate) fn cost(self, tokens_in: u64, tokens_out: u64, month: &str) -> Micros {
        let (price_in, price_out) = self.prices(month);
        let sum = tokens_in
            .saturating_mul(price_in)
            .saturating_add(tokens_out.saturating_mul(price_out));
        sum.div_ceil(1000)
    }

    /// The most that an answer can cost. A token has at least one byte.
    pub(crate) fn highest_cost(self, body: usize, longest_answer: u32, month: &str) -> Micros {
        let tokens = body as u64 + ADDED_TOKENS;
        // OpenAI takes a quarter more for what it puts into its cache.
        let tokens = match self.provider() {
            Provider::Anthropic => tokens,
            Provider::OpenAi => tokens + tokens.div_ceil(4),
        };
        self.cost(tokens, longest_answer.into(), month)
    }
}

/// The server adds some text of its own to a request.
const ADDED_TOKENS: u64 = 2_000;
