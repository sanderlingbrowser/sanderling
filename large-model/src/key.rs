//! The user's key. It is wiped from memory when it is dropped, and nothing can print it.

use std::fmt;

use zeroize::Zeroizing;

use crate::Provider;

/// Longer ones are no keys.
const LONGEST: usize = 300;
const SHORTEST: usize = 40;
/// "OpenAI" in Base64.
const IN_OLD_OPENAI_KEYS: &str = "T3BlbkFJ";

#[derive(Clone)]
pub struct Key(Zeroizing<String>, Provider);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyMistake {
    /// Something else, such as a password. It must not be sent anywhere.
    NoKey,
    /// It could change the whole organization, or is a sign-in of another program.
    TooPowerful,
}

impl Key {
    /// Checks the shape only.
    pub fn parse(typed: &str) -> Result<Self, KeyMistake> {
        let typed = typed.trim();
        let is_any = |starts: &[&str]| starts.iter().any(|start| typed.starts_with(start));
        if is_any(&[
            "sk-ant-admin",
            "sk-ant-oat",
            "sk-ant-ort",
            "sk-ant-sid",
            "sk-admin-",
        ]) {
            return Err(KeyMistake::TooPowerful);
        }
        let provider = if is_any(&["sk-ant-"]) {
            Provider::Anthropic
        } else if is_any(&["sk-proj-", "sk-svcacct-"])
            || is_any(&["sk-"]) && typed.contains(IN_OLD_OPENAI_KEYS)
        {
            Provider::OpenAi
        } else {
            // Others have keys that start with "sk-" too, which OpenAI must not get.
            return Err(KeyMistake::NoKey);
        };
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        if !(SHORTEST..=LONGEST).contains(&typed.len()) || !typed.bytes().all(is_plain) {
            return Err(KeyMistake::NoKey);
        }
        Ok(Self(Zeroizing::new(typed.to_owned()), provider))
    }

    /// Whose key it is. Nobody else gets it.
    pub fn provider(&self) -> Provider {
        self.1
    }

    /// For the header of the request, and for the sealed file. Nothing else may use it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Enough for telling two keys apart.
    pub fn end(&self) -> String {
        self.0[self.0.len() - 4..].to_owned()
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Key(…)")
    }
}

impl KeyMistake {
    pub fn text(self) -> &'static str {
        match self {
            Self::NoKey => "This is no API key of Anthropic or OpenAI.",
            Self::TooPowerful => "This key can do too much. Please make a normal API key.",
        }
    }
}
