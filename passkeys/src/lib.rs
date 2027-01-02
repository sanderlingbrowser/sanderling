//! Passkeys and security keys (WebAuthn). Windows shows its own window for them: for Windows Hello,
//! for keys that are plugged in, and for phones. The secret never reaches the browser. On other
//! systems, `authenticator/` does all of that.
//!
//! Pages ask with a [`Request`], which goes from the page's process to the browser's.

use serde::{Deserialize, Serialize};

mod public_key;
pub use public_key::public_key;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Asking, has_own_device, is_available};

/// What a page wants. The names are those of <https://www.w3.org/TR/webauthn-3/>.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Request {
    /// The site that the passkey is for. The browser has to check that the page belongs to it.
    pub site: String,
    pub challenge: Vec<u8>,
    /// In milliseconds.
    pub timeout: u32,
    /// Whether the person has to show who they are, with a PIN, a finger or their face.
    pub verification: Need,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Need {
    Required,
    Preferred,
    Discouraged,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Kind {
    Create(Box<Create>),
    Use {
        /// Any passkey for the site, if there are none here.
        allowed: Vec<Known>,
        /// For keys from before there were passkeys.
        app_id: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Create {
    pub site_name: String,
    /// At most 64 bytes.
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub display_name: String,
    /// COSE numbers, the best first.
    pub algorithms: Vec<i32>,
    /// A device that has one of these must not make another.
    pub excluded: Vec<Known>,
    pub device: Device,
    /// Whether the device itself has to know the passkey, so that nobody needs to type a name.
    pub discoverable: Need,
    pub attestation: Attestation,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Device {
    Any,
    /// This computer.
    Own,
    /// A security key or a phone.
    Other,
}

/// Whether the site wants proof of what kind of device it is.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Attestation {
    None,
    Indirect,
    Direct,
}

/// A passkey that the site knows.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Known {
    pub id: Vec<u8>,
    /// How to reach its device, such as `usb`. Unknown ones are left out.
    pub transports: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Answer {
    pub id: Vec<u8>,
    pub client_data: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    /// Whether it is on this computer, if that is known.
    pub is_own_device: Option<bool>,
    pub kind: AnswerKind,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum AnswerKind {
    Created {
        attestation: Vec<u8>,
        transports: Vec<String>,
        is_discoverable: Option<bool>,
    },
    Used {
        signature: Vec<u8>,
        user_id: Option<Vec<u8>>,
        /// Whether the key was made for the `app_id`.
        is_for_app_id: bool,
    },
}

/// Why there is no answer, by the name of the error that the page gets.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Refusal {
    /// Also when the person has cancelled it, or there was no such passkey: the page must not know.
    NotAllowed,
    /// The device has a passkey for this person already.
    InvalidState,
    Constraint,
    NotSupported,
    /// The page does not belong to the site.
    Security,
    /// Something else is in progress.
    Operation,
    Unknown,
}

impl Request {
    /// Whether a page of this host may ask. `is_public_suffix` knows names such as `co.uk`, below
    /// which anyone can have a site, and `site_of` gives the part of a name that someone owns.
    pub fn is_for<'a>(
        &'a self,
        scheme: &str,
        host: &'a str,
        is_public_suffix: impl Fn(&str) -> bool,
        site_of: impl for<'b> Fn(&'b str) -> &'b str,
    ) -> bool {
        let is_local = host == "localhost" || host.ends_with(".localhost");
        if scheme != "https" && !(scheme == "http" && is_local) {
            return false;
        }
        let is_above = !self.site.is_empty()
            && !is_public_suffix(&self.site)
            && host
                .strip_suffix(self.site.as_str())
                .is_some_and(|rest| rest.ends_with('.'));
        if self.site != host && !is_above {
            return false;
        }
        let Kind::Use {
            app_id: Some(app_id),
            ..
        } = &self.kind
        else {
            return true;
        };
        // An address of the same owner, without a user name, a port or anything else odd.
        let Some(address) = app_id.strip_prefix("https://") else {
            return false;
        };
        let end = address.find(['/', '?', '#']).unwrap_or(address.len());
        let domain = &address[..end];
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-".contains(&byte);
        domain.bytes().all(is_plain) && (domain == host || site_of(domain) == site_of(host))
    }

    /// What the device signs. `origin` is that of the page, as text.
    pub fn client_data(&self, origin: &str) -> Vec<u8> {
        let kind = match self.kind {
            Kind::Create(_) => "webauthn.create",
            Kind::Use { .. } => "webauthn.get",
        };
        let challenge = base64url(&self.challenge);
        // The order counts for some sites. An origin has no characters that JSON has to escape.
        format!(
            r#"{{"type":"{kind}","challenge":"{challenge}","origin":"{origin}","crossOrigin":false}}"#
        )
        .into_bytes()
    }
}

/// Without `=` at the end, as WebAuthn wants it.
pub fn base64url(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let byte = |index: usize| u32::from(part.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for letter in 0..=part.len() {
            text.push(LETTERS[(bits >> (18 - 6 * letter)) as usize & 63].into());
        }
    }
    text
}

/// The bytes of such a text.
pub fn from_base64url(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for letter in text.bytes() {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            b'a'..=b'z' => letter - b'a' + 26,
            b'0'..=b'9' => letter - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    // One letter alone is not a byte.
    (text.len() % 4 != 1).then_some(bytes)
}

/// Elsewhere the browser asks by itself, with `authenticator/`.
#[cfg(not(windows))]
pub fn is_available() -> bool {
    true
}

#[cfg(not(windows))]
static HAS_OWN_DEVICE: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Says how to find out whether this computer can keep passkeys.
#[cfg(not(windows))]
pub fn set_own_device(has_own_device: fn() -> bool) {
    let _ = HAS_OWN_DEVICE.set(has_own_device);
}

/// Whether this computer can keep passkeys, and can find out who uses them.
#[cfg(not(windows))]
pub fn has_own_device() -> bool {
    HAS_OWN_DEVICE.get().is_some_and(|has_own_device| has_own_device())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_back() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (&[0xFB, 0xFF, 0xFE], "-__-"),
        ] {
            assert_eq!(base64url(bytes), text);
            assert_eq!(from_base64url(text).as_deref(), Some(bytes));
        }
        assert_eq!(from_base64url("A"), None);
        assert_eq!(from_base64url("Zg=="), None);
    }

    #[test]
    fn sites() {
        let is_public = |name: &str| ["com", "co.uk", "github.io"].contains(&name);
        fn site_of(name: &str) -> &str {
            let dot = name.rmatch_indices('.').nth(1);
            dot.map_or(name, |(dot, _)| &name[dot + 1..])
        }
        let may = |scheme: &str, host: &str, site: &str, app_id: Option<&str>| {
            let request = Request {
                site: site.to_owned(),
                challenge: Vec::new(),
                timeout: 0,
                verification: Need::Preferred,
                kind: Kind::Use {
                    allowed: Vec::new(),
                    app_id: app_id.map(str::to_owned),
                },
            };
            request.is_for(scheme, host, is_public, site_of)
        };
        for (scheme, host, site, expected) in [
            ("https", "example.com", "example.com", true),
            ("https", "login.example.com", "example.com", true),
            ("https", "login.example.com", "login.example.com", true),
            ("http", "localhost", "localhost", true),
            ("https", "example.com", "login.example.com", false),
            ("https", "badexample.com", "example.com", false),
            ("https", "example.com", "com", false),
            ("https", "a.co.uk", "co.uk", false),
            ("https", "a.github.io", "github.io", false),
            ("https", "example.com", "", false),
            ("https", "example.com", ".com", false),
            ("http", "example.com", "example.com", false),
            ("chrome-extension", "example.com", "example.com", false),
        ] {
            assert_eq!(may(scheme, host, site, None), expected, "{host} for {site}");
        }
        for (app_id, expected) in [
            ("https://www.example.com/u2f.json", true),
            ("https://login.example.com", true),
            ("http://example.com/u2f.json", false),
            ("https://other.com/u2f.json", false),
            ("https://other.com/.example.com", false),
            ("https://other.com?.example.com", false),
            ("https://example.com:8080", false),
            (r"https://other.com\.example.com", false),
        ] {
            let is_right = may("https", "login.example.com", "example.com", Some(app_id));
            assert_eq!(is_right, expected, "{app_id}");
        }
    }

    #[test]
    fn what_is_signed() {
        let request = Request {
            site: "example.com".to_owned(),
            challenge: b"foo".to_vec(),
            timeout: 0,
            verification: Need::Preferred,
            kind: Kind::Use {
                allowed: Vec::new(),
                app_id: None,
            },
        };
        assert_eq!(
            String::from_utf8(request.client_data("https://example.com")).unwrap(),
            r#"{"type":"webauthn.get","challenge":"Zm9v","origin":"https://example.com","crossOrigin":false}"#
        );
    }
}
