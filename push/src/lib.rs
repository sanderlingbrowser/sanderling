//! The encryption of push messages, [RFC 8291](https://www.rfc-editor.org/rfc/rfc8291): a site's
//! server encrypts each one for the browser, so that the service in between cannot read it.
//!
//! Everything that comes in here is from somebody else, and any of it can be wrong.

use aes_gcm::aead::{Aead, KeyInit, Nonce};
use aes_gcm::{Aes128Gcm, Key};
use hkdf::Hkdf;
use p256::ecdh::diffie_hellman;
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use sha2::Sha256;

pub const PUBLIC_KEY: usize = 65;
pub const PRIVATE_KEY: usize = 32;
pub const SECRET: usize = 16;
const SALT: usize = 16;
const TAG: usize = 16;
/// Of the header, before the key of the sender: salt, size of the records, length of the key.
const HEADER: usize = SALT + 4 + 1;

/// What a browser has for one subscription.
#[derive(Clone)]
pub struct Keys {
    private: SecretKey,
    secret: [u8; SECRET],
}

impl Keys {
    /// None if the system has no random numbers.
    pub fn new() -> Option<Self> {
        let secret = random()?;
        // Nearly every number is a key.
        let private = (0..8).find_map(|_| SecretKey::from_slice(&random::<PRIVATE_KEY>()?).ok())?;
        Some(Self { private, secret })
    }

    pub fn from_bytes(private: &[u8], secret: &[u8]) -> Option<Self> {
        let private = SecretKey::from_slice(private).ok()?;
        Some(Self { private, secret: secret.try_into().ok()? })
    }

    pub fn private(&self) -> Vec<u8> {
        self.private.to_bytes().to_vec()
    }

    pub fn secret(&self) -> &[u8] {
        &self.secret
    }

    pub fn public(&self) -> Vec<u8> {
        point(&self.private.public_key())
    }

    /// The text of a message with the encoding `aes128gcm`. None if it is not for these keys, or
    /// somebody has changed it.
    pub fn decrypt(&self, message: &[u8]) -> Option<Vec<u8>> {
        let (header, rest) = message.split_at_checked(HEADER)?;
        let (salt, sizes) = header.split_at(SALT);
        let record = u32::from_be_bytes(sizes[..4].try_into().ok()?) as usize;
        let (sender, sealed) = rest.split_at_checked(usize::from(sizes[4]))?;
        // There is only ever one record, see section 4.
        if sender.len() != PUBLIC_KEY || sealed.len() <= TAG || sealed.len() > record {
            return None;
        }
        let sender = PublicKey::from_sec1_bytes(sender).ok()?;
        let public = self.private.public_key();
        let (key, nonce) = derive(&self.private, &sender, &self.secret, salt, &public, &sender)?;
        let mut text = Aes128Gcm::new(&key).decrypt(&nonce, sealed).ok()?;
        // After the text comes a 2, and then as many zeros as the sender likes.
        let end = text.iter().rposition(|byte| *byte != 0)?;
        if text[end] != 2 {
            return None;
        }
        text.truncate(end);
        Some(text)
    }
}

/// Whether this is the public key of a server, a point on the curve.
pub fn is_public_key(bytes: &[u8]) -> bool {
    bytes.len() == PUBLIC_KEY && PublicKey::from_sec1_bytes(bytes).is_ok()
}

pub fn random<const LENGTH: usize>() -> Option<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

/// What the server of a site does, for tests.
pub fn encrypt(text: &[u8], public: &[u8], secret: &[u8]) -> Option<Vec<u8>> {
    encrypt_with(text, public, secret, &Keys::new()?.private, &random()?)
}

fn encrypt_with(
    text: &[u8],
    public: &[u8],
    secret: &[u8],
    private: &SecretKey,
    salt: &[u8; SALT],
) -> Option<Vec<u8>> {
    let receiver = PublicKey::from_sec1_bytes(public).ok()?;
    let sender = private.public_key();
    let (key, nonce) = derive(private, &receiver, secret, salt, &receiver, &sender)?;
    let sealed = Aes128Gcm::new(&key).encrypt(&nonce, &*[text, &[2]].concat()).ok()?;
    let sizes = [&4096_u32.to_be_bytes()[..], &[PUBLIC_KEY as u8]].concat();
    Some([&salt[..], &sizes, &point(&sender), &sealed].concat())
}

fn point(key: &PublicKey) -> Vec<u8> {
    key.to_sec1_point(false).as_bytes().to_vec()
}

/// Section 3.4: the key and the nonce of a message.
fn derive(
    own: &SecretKey,
    other: &PublicKey,
    secret: &[u8],
    salt: &[u8],
    receiver: &PublicKey,
    sender: &PublicKey,
) -> Option<(Key<Aes128Gcm>, Nonce<Aes128Gcm>)> {
    let shared = diffie_hellman(own.to_nonzero_scalar(), other.as_affine());
    let info = [b"WebPush: info\0", &*point(receiver), &point(sender)].concat();
    let mut input = [0; 32];
    Hkdf::<Sha256>::new(Some(secret), shared.raw_secret_bytes()).expand(&info, &mut input).ok()?;
    let keys = Hkdf::<Sha256>::new(Some(salt), &input);
    let (mut key, mut nonce) = ([0; 16], [0; 12]);
    keys.expand(b"Content-Encoding: aes128gcm\0", &mut key).ok()?;
    keys.expand(b"Content-Encoding: nonce\0", &mut nonce).ok()?;
    Some((key.into(), nonce.into()))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;

    fn bytes(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// Section 5 of the RFC.
    const MESSAGE: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg\
        Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBW\
        LVWGNWQexSgSxsj_Qulcy4a-fN";
    const TEXT: &[u8] = b"When I grow up, I want to be a watermelon";

    fn keys() -> Keys {
        let private = bytes("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94");
        Keys::from_bytes(&private, &bytes("BTBZMqHH6r4Tts7J_aSIgg")).unwrap()
    }

    #[test]
    fn the_example_of_the_rfc() {
        let keys = keys();
        let public = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkN\
            toIAiw4";
        assert_eq!(keys.public(), bytes(public));
        assert_eq!(keys.decrypt(&bytes(MESSAGE)).as_deref(), Some(TEXT));
        let sender = SecretKey::from_slice(&bytes("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw"));
        let salt = bytes("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let own = encrypt_with(TEXT, &keys.public(), keys.secret(), &sender.unwrap(), &salt);
        assert_eq!(own, Some(bytes(MESSAGE)));
    }

    #[test]
    fn wrong_messages_are_nothing() {
        let (keys, message) = (keys(), bytes(MESSAGE));
        for length in 0..message.len() {
            assert_eq!(keys.decrypt(&message[..length]), None);
        }
        for place in 0..message.len() {
            let mut other = message.clone();
            other[place] ^= 1;
            // A record may be larger than it says.
            let is_size = (SALT..SALT + 4).contains(&place);
            assert!(is_size || keys.decrypt(&other).is_none(), "{place}");
        }
        assert_eq!(Keys::new().unwrap().decrypt(&message), None);
    }

    #[test]
    fn there_and_back() {
        let keys = Keys::new().unwrap();
        let same = Keys::from_bytes(&keys.private(), keys.secret()).unwrap();
        for text in [&b""[..], b"\0\0", b"a\x02\0", &[7; 3000]] {
            let message = encrypt(text, &keys.public(), keys.secret()).unwrap();
            assert_eq!(same.decrypt(&message).as_deref(), Some(text));
        }
        assert!(is_public_key(&keys.public()) && !is_public_key(&[4; 65]) && !is_public_key(b""));
    }
}
