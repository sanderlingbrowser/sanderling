//! What does not depend on Cloudflare: addresses, signatures of senders, and limits.

use aes_gcm::aead::{Aead, KeyInit, Nonce, Payload};
use aes_gcm::{Aes256Gcm, Key};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What every push service has to take, [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030#section-7.2).
pub const MOST_BODY: usize = 4096;
/// In seconds.
pub const LONGEST_STAY: u64 = 7 * 24 * 60 * 60;
pub const MOST_WAITING: usize = 20;
pub const MOST_SUBSCRIPTIONS: usize = 200;
pub const MOST_A_MINUTE: usize = 60;
/// A signature is good for a day, [RFC 8292](https://www.rfc-editor.org/rfc/rfc8292#section-2).
/// The clock of a server can be a little off.
const LONGEST_SIGNATURE: u64 = 24 * 60 * 60 + 300;

const NONCE: usize = 12;
/// Says what the key is for.
const PURPOSE: &[u8] = b"Sanderling push address 1";

/// Says no, with a status of HTTP.
#[derive(Debug, PartialEq)]
pub struct No(pub u16, pub &'static str);

pub fn encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Some senders fill up the end.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text)
        .or_else(|_| URL_SAFE.decode(text))
        .ok()
}

/// A browser shows that it is the same one with a secret that only it has, as the password of any
/// name. This is what it is called here.
pub fn browser(authorization: &str) -> Option<[u8; 32]> {
    let login = STANDARD
        .decode(authorization.strip_prefix("Basic ")?)
        .ok()?;
    let (_, secret) = std::str::from_utf8(&login).ok()?.split_once(':')?;
    let secret = decode(secret).filter(|secret| secret.len() == 32)?;
    Some(Sha256::digest(secret).into())
}

/// Where a message goes to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub browser: [u8; 32],
    /// Chosen by the browser.
    pub subscription: [u8; 16],
}

impl Target {
    /// The end of the address that a site gets. Only the relay can read it, so two sites cannot
    /// find out that they have the same user.
    pub fn seal(&self, key: &[u8; 32], nonce: &[u8; NONCE]) -> String {
        let plain = [&self.browser[..], &self.subscription].concat();
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
        let payload = Payload {
            msg: &plain,
            aad: PURPOSE,
        };
        let sealed = cipher.encrypt(&Nonce::<Aes256Gcm>::from(*nonce), payload);
        encode(&[&nonce[..], &sealed.expect("48 bytes are not too long")].concat())
    }

    pub fn open(text: &str, key: &[u8; 32]) -> Option<Self> {
        let bytes = decode(text)?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE)?;
        let nonce: [u8; NONCE] = nonce.try_into().ok()?;
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
        let payload = Payload {
            msg: sealed,
            aad: PURPOSE,
        };
        let plain = cipher
            .decrypt(&Nonce::<Aes256Gcm>::from(nonce), payload)
            .ok()?;
        let (browser, subscription) = plain.split_at_checked(32)?;
        Some(Self {
            browser: browser.try_into().ok()?,
            subscription: subscription.try_into().ok()?,
        })
    }
}

/// A public key of a site, as it comes from the browser.
pub fn is_key(bytes: &[u8]) -> bool {
    bytes.len() == 65 && VerifyingKey::from_sec1_bytes(bytes).is_ok()
}

/// Checks who sends, [RFC 8292](https://www.rfc-editor.org/rfc/rfc8292). Gives the public key.
pub fn sender(authorization: Option<&str>, origin: &str, now: u64) -> Result<Vec<u8>, No> {
    const WRONG: No = No(403, "the signature is wrong");
    let value = authorization.ok_or(No(401, "a VAPID signature is needed"))?;
    let (scheme, rest) = value.split_once(' ').ok_or(WRONG)?;
    if !scheme.eq_ignore_ascii_case("vapid") {
        return Err(No(401, "a VAPID signature is needed"));
    }
    let part = |name: &str| {
        rest.split(',')
            .find_map(|part| part.trim().strip_prefix(name)?.strip_prefix('='))
    };
    let (token, key) = part("t").zip(part("k")).ok_or(WRONG)?;
    let key = decode(key).filter(|key| is_key(key)).ok_or(WRONG)?;
    let (signed, signature) = token.rsplit_once('.').ok_or(WRONG)?;
    let (header, claims) = signed.split_once('.').ok_or(WRONG)?;

    #[derive(Deserialize)]
    struct Header {
        alg: String,
    }
    #[derive(Deserialize)]
    struct Claims {
        aud: String,
        exp: f64,
    }
    let header = decode(header).ok_or(WRONG)?;
    let header: Header = serde_json::from_slice(&header).map_err(|_| WRONG)?;
    if header.alg != "ES256" {
        return Err(WRONG);
    }
    let signature = decode(signature).ok_or(WRONG)?;
    let signature = Signature::from_slice(&signature).map_err(|_| WRONG)?;
    let verifier = VerifyingKey::from_sec1_bytes(&key).map_err(|_| WRONG)?;
    verifier
        .verify(signed.as_bytes(), &signature)
        .map_err(|_| WRONG)?;

    let claims = decode(claims).ok_or(WRONG)?;
    let claims: Claims = serde_json::from_slice(&claims).map_err(|_| WRONG)?;
    if claims.aud.trim_end_matches('/') != origin {
        return Err(No(403, "the signature is for another push service"));
    }
    if claims.exp < now as f64 || claims.exp > (now + LONGEST_SIGNATURE) as f64 {
        return Err(No(
            403,
            "the signature has ended, or is for more than a day",
        ));
    }
    Ok(key)
}

/// A topic replaces the message before it, [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030#section-5.4).
pub fn topic(value: Option<&str>) -> Result<String, No> {
    let value = value.unwrap_or_default();
    let is_right = value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    is_right
        .then(|| value.to_owned())
        .ok_or(No(400, "the topic is wrong"))
}

/// How long the message may wait, in seconds.
pub fn stay(value: Option<&str>) -> Result<u64, No> {
    let value = value.ok_or(No(400, "TTL is missing"))?.trim();
    let is_number = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number {
        return Err(No(400, "TTL is not a number"));
    }
    // One that is too large for the number is long enough.
    Ok(value.parse().unwrap_or(LONGEST_STAY).min(LONGEST_STAY))
}

/// Without text there is no encoding either.
pub fn check_body(encoding: Option<&str>, length: usize) -> Result<(), No> {
    if length > MOST_BODY {
        return Err(No(413, "the message has more than 4096 bytes"));
    }
    match encoding {
        Some("aes128gcm") => Ok(()),
        None | Some("") if length == 0 => Ok(()),
        _ => Err(No(415, "the message has to be encrypted with aes128gcm")),
    }
}

/// What the browser says over its connection. Numbers of subscriptions and keys are in base64.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FromBrowser {
    Subscribe {
        id: String,
        key: String,
    },
    Unsubscribe {
        id: String,
    },
    /// The message with this number has arrived.
    Done(i64),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToBrowser<'a> {
    /// The first thing that it hears: the subscriptions that the relay still has.
    Known(Vec<String>),
    Subscribed {
        id: &'a str,
        address: &'a str,
    },
    Refused {
        id: &'a str,
    },
    Message {
        number: i64,
        id: &'a str,
        body: &'a str,
    },
}

pub fn subscription(id: &str) -> Option<[u8; 16]> {
    decode(id)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;
    use p256::elliptic_curve::Generate;

    use super::*;

    const ORIGIN: &str = "https://push.example";
    const NOW: u64 = 1_800_000_000;

    fn signed(key: &SigningKey, header: &str, claims: &str) -> String {
        let text = format!(
            "{}.{}",
            encode(header.as_bytes()),
            encode(claims.as_bytes())
        );
        let signature: Signature = key.sign(text.as_bytes());
        let public = key.verifying_key().to_sec1_point(false);
        format!(
            "vapid t={text}.{}, k={}",
            encode(&signature.to_bytes()),
            encode(public.as_bytes())
        )
    }

    fn claims(audience: &str, end: u64) -> String {
        format!(r#"{{"aud":"{audience}","exp":{end},"sub":"mailto:a@b.example"}}"#)
    }

    const HEADER: &str = r#"{"typ":"JWT","alg":"ES256"}"#;

    #[test]
    fn senders_sign() {
        let key = SigningKey::generate();
        let good = signed(&key, HEADER, &claims(ORIGIN, NOW + 3600));
        let public = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
        assert_eq!(sender(Some(&good), ORIGIN, NOW), Ok(public));
        for bad in [
            signed(&key, HEADER, &claims("https://other.example", NOW + 3600)),
            signed(&key, HEADER, &claims(ORIGIN, NOW - 1)),
            signed(&key, HEADER, &claims(ORIGIN, NOW + 48 * 3600)),
            signed(&key, r#"{"alg":"none"}"#, &claims(ORIGIN, NOW + 3600)),
            good.replace("vapid t=e", "vapid t=f"),
            // Somebody else's key.
            {
                let other = signed(&SigningKey::generate(), HEADER, &claims(ORIGIN, NOW + 3600));
                let (text, _) = good.split_once(", k=").unwrap();
                format!("{text}, k={}", other.split_once(", k=").unwrap().1)
            },
            "vapid".into(),
            "vapid t=a.b.c".into(),
        ] {
            assert_eq!(sender(Some(&bad), ORIGIN, NOW).unwrap_err().0, 403, "{bad}");
        }
        assert_eq!(sender(None, ORIGIN, NOW).unwrap_err().0, 401);
        assert_eq!(sender(Some("Bearer x"), ORIGIN, NOW).unwrap_err().0, 401);
    }

    #[test]
    fn addresses_say_nothing() {
        let target = Target {
            browser: [7; 32],
            subscription: [9; 16],
        };
        let (one, two) = (
            target.seal(&[1; 32], &[1; 12]),
            target.seal(&[1; 32], &[2; 12]),
        );
        assert_ne!(one[16..], two[16..]);
        assert_eq!(Target::open(&one, &[1; 32]), Some(target));
        assert_eq!(Target::open(&one, &[2; 32]), None);
        assert_eq!(Target::open(&one[..one.len() - 2], &[1; 32]), None);
        assert_eq!(Target::open("", &[1; 32]), None);
    }

    #[test]
    fn headers_have_limits() {
        assert_eq!(stay(Some("60")), Ok(60));
        assert_eq!(stay(Some("99999999999999999999999")), Ok(LONGEST_STAY));
        assert!(stay(Some("-1")).is_err() && stay(Some("")).is_err() && stay(None).is_err());
        assert_eq!(topic(None), Ok(String::new()));
        assert!(topic(Some("mail-1_x")).is_ok() && topic(Some("a b")).is_err());
        assert!(topic(Some(&"a".repeat(33))).is_err());
        assert!(check_body(None, 0).is_ok() && check_body(Some("aes128gcm"), 4096).is_ok());
        assert_eq!(check_body(Some("aes128gcm"), 4097).unwrap_err().0, 413);
        assert_eq!(check_body(None, 5).unwrap_err().0, 415);
        assert_eq!(check_body(Some("aesgcm"), 5).unwrap_err().0, 415);
    }

    #[test]
    fn browsers_speak() {
        let text = r#"{"subscribe":{"id":"a","key":"b"}}"#;
        let expected = FromBrowser::Subscribe {
            id: "a".into(),
            key: "b".into(),
        };
        assert_eq!(serde_json::from_str::<FromBrowser>(text).unwrap(), expected);
        assert_eq!(
            serde_json::from_str::<FromBrowser>(r#"{"done":5}"#).unwrap(),
            FromBrowser::Done(5)
        );
        let login = |length| {
            let login = format!("browser:{}", encode(&vec![1; length]));
            browser(&format!("Basic {}", STANDARD.encode(login)))
        };
        assert!(login(32).is_some() && login(31).is_none());
        assert!(browser("Basic x").is_none() && browser("").is_none());
    }
}
