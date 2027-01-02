//! Passkeys on a phone or tablet that is near ("hybrid" in CTAP 2.2, "caBLE" in Chromium).
//!
//! The screen shows a secret as a QR code. The phone reads it, connects to a server of its maker,
//! and says over Bluetooth which one that is, encrypted with the secret. Only who is near hears
//! that, so nobody can use a code that was sent to them from elsewhere. Then both talk through the
//! server, which cannot read any of it.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use p256::{PublicKey, SecretKey};

use crate::cbor::{Value, map};
use crate::crypto::{self, Key};
use crate::ctap::{self, Info, Trouble};
use crate::hid::Watcher;

/// The servers that have a number: those of Google and Apple. Others have names made from theirs.
const SERVERS: [&str; 2] = ["cable.ua5v.com", "cable.auth.com"];
pub const PROTOCOL: &str = "fido.cable";

const GLANCE: Duration = Duration::from_millis(100);
/// For the phone to answer while it does not wait for the person.
const PATIENCE: Duration = Duration::from_secs(20);

/// The connection through the server.
pub trait Tunnel {
    fn send(&mut self, message: Vec<u8>) -> Result<(), Trouble>;
    /// None if nothing has come in this time.
    fn receive(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, Trouble>;
}

/// Why nobody can hear phones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoRadio {
    Missing,
    Off,
    /// The person does not let the browser use it.
    Forbidden,
    /// The browser is in a Flatpak that may not reach it.
    Shut,
}

/// What phones near by say, as far as it is about passkeys.
pub trait Radio {
    /// None if nothing was heard in this time.
    fn listen(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, NoRadio>;
}

/// A question that the screen shows as a QR code.
pub struct Code {
    secret: [u8; 16],
    own: SecretKey,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wish {
    Use,
    Make { is_discoverable: bool },
}

impl Code {
    pub fn new(wish: Wish) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |now| now.as_secs() as i64);
        Self::from(wish, crypto::random(), crypto::new_key(), now)
    }

    fn from(wish: Wish, secret: [u8; 16], own: SecretKey, now: i64) -> Self {
        let content = map([
            (
                0,
                Some(Value::Bytes(crypto::point(&own.public_key(), true))),
            ),
            (1, Some(secret[..].into())),
            (2, Some((SERVERS.len() as i64).into())),
            (3, Some(now.into())),
            // Nothing is kept about the phone, so that it has to be near each time. That this is
            // there at all says which version of the protocol it is.
            (4, Some(false.into())),
            (5, Some(if wish == Wish::Use { "ga" } else { "mc" }.into())),
            (
                6,
                (wish
                    == Wish::Make {
                        is_discoverable: false,
                    })
                .then(|| true.into()),
            ),
        ]);
        Self {
            secret,
            own,
            text: format!("FIDO:/{}", digits(&content.write())),
        }
    }

    /// `purpose` keeps the keys apart that are made from the secret.
    fn derive<const N: usize>(&self, salt: &[u8], purpose: u8) -> [u8; N] {
        crypto::hkdf(salt, &self.secret, &[purpose, 0, 0, 0])
    }

    /// What a phone has said, if it has read this code.
    pub fn place(&self, heard: &[u8]) -> Option<Place> {
        let (sealed, proof) = heard.split_first_chunk::<16>()?;
        let keys: [u8; 64] = self.derive(&[], 1);
        let (cipher, mac) = keys.split_first_chunk::<32>()?;
        if !crypto::is_same(&crypto::hmac(mac, sealed)[..4], proof) {
            return None;
        }
        let plain = crypto::decrypt_blocks(cipher, [0; 16], sealed);
        let plain: [u8; 16] = plain.try_into().ok()?;
        if plain[0] != 0 {
            return None;
        }
        let server = server(u16::from_le_bytes([plain[14], plain[15]]))?;
        let tunnel: [u8; 16] = self.derive(&[], 2);
        Some(Place {
            address: format!(
                "wss://{server}/cable/connect/{}/{}",
                hex(&plain[11..14]),
                hex(&tunnel)
            ),
            key: self.derive(&plain, 3),
        })
    }
}

/// Where the phone waits, and what shows that we have heard it.
#[derive(Debug, PartialEq)]
pub struct Place {
    pub address: String,
    key: Key,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// QR codes have room for more digits than letters. Seven bytes at a time, the lowest first.
fn digits(bytes: &[u8]) -> String {
    let part = |part: &[u8]| {
        let number = part
            .iter()
            .rev()
            .fold(0, |all, byte| all << 8 | u64::from(*byte));
        let width = [0, 3, 5, 8, 10, 13, 15, 17][part.len()];
        format!("{number:0width$}")
    };
    bytes.chunks(7).map(part).collect()
}

fn server(number: u16) -> Option<String> {
    const LETTERS: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    if number < 256 {
        return SERVERS
            .get(usize::from(number))
            .map(|name| (*name).to_owned());
    }
    let hash = crypto::sha256(&[b"caBLEv2 tunnel server domain", &number.to_le_bytes(), &[0]]);
    let mut rest = u64::from_le_bytes(*hash.first_chunk()?);
    let end = [".com", ".org", ".net", ".info"][rest as usize & 3];
    rest >>= 2;
    let mut name = "cable.".to_owned();
    while rest != 0 {
        name.push(LETTERS[rest as usize & 31].into());
        rest >>= 5;
    }
    Some(name + end)
}

// Agreeing on keys with the phone: the pattern KNpsk0 of the Noise protocol

struct Noise {
    chain: Key,
    hash: Key,
    cipher: Key,
    /// How often this cipher was used.
    count: u32,
}

impl Noise {
    fn new(key: &Key, own: &PublicKey) -> Self {
        let name = *b"Noise_KNpsk0_P256_AESGCM_SHA256\0";
        let mut noise = Self {
            chain: name,
            hash: name,
            cipher: [0; 32],
            count: 0,
        };
        // That it is the browser whose long key the phone knows.
        noise.add(&[1]);
        noise.add(&crypto::point(own, false));
        let keys: [u8; 96] = crypto::hkdf(&noise.chain, key, &[]);
        let (parts, _) = keys.as_chunks::<32>();
        noise.chain = parts[0];
        noise.add(&parts[1]);
        noise.cipher = parts[2];
        noise
    }

    fn add(&mut self, bytes: &[u8]) {
        self.hash = crypto::sha256(&[&self.hash, bytes]);
    }

    fn mix(&mut self, secret: &[u8]) {
        let keys: [u8; 64] = crypto::hkdf(&self.chain, secret, &[]);
        let (parts, _) = keys.as_chunks::<32>();
        (self.chain, self.cipher, self.count) = (parts[0], parts[1], 0);
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&self.count.to_be_bytes());
        self.count += 1;
        nonce
    }

    /// Proves that we know the same as the other side.
    fn proof(&mut self) -> Vec<u8> {
        let nonce = self.nonce();
        let proof = crypto::seal(&self.cipher, nonce, &[], &self.hash);
        self.add(&proof);
        proof
    }

    fn is_proof(&mut self, proof: &[u8]) -> bool {
        let nonce = self.nonce();
        let content = crypto::open(&self.cipher, nonce, proof, &self.hash);
        self.add(proof);
        content.is_some_and(|content| content.is_empty())
    }

    /// One for each direction, that of the browser first.
    fn keys(&self) -> [Key; 2] {
        let keys: [u8; 64] = crypto::hkdf(&self.chain, &[], &[]);
        let (parts, _) = keys.as_chunks::<32>();
        [parts[0], parts[1]]
    }
}

/// Encrypts one direction.
struct Cipher {
    key: Key,
    count: u32,
    /// Phones that speak the first version number their messages in another way.
    is_old: bool,
}

impl Cipher {
    fn new(key: Key) -> Self {
        Self {
            key,
            count: 0,
            is_old: false,
        }
    }

    fn beside(&self) -> ([u8; 12], &'static [u8]) {
        let mut nonce = [0; 12];
        match self.is_old {
            true => nonce[..4].copy_from_slice(&self.count.to_le_bytes()),
            false => nonce[8..].copy_from_slice(&self.count.to_be_bytes()),
        }
        (nonce, if self.is_old { &[2] } else { &[] })
    }

    /// The length only shows in steps of 32.
    fn seal(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble> {
        let length = (message.len() + 32) & !31;
        let mut padded = message.to_vec();
        padded.resize(length, 0);
        padded[length - 1] = (length - message.len() - 1) as u8;
        let (nonce, beside) = self.beside();
        self.count = self.count.checked_add(1).ok_or(Trouble::Strange)?;
        Ok(crypto::seal(&self.key, nonce, &padded, beside))
    }

    fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, Trouble> {
        let (nonce, beside) = self.beside();
        let content = crypto::open(&self.key, nonce, sealed, beside);
        let mut content = content.ok_or(Trouble::Strange)?;
        self.count = self.count.checked_add(1).ok_or(Trouble::Strange)?;
        let padding = usize::from(*content.last().ok_or(Trouble::Strange)?) + 1;
        let length = content.len().checked_sub(padding).ok_or(Trouble::Strange)?;
        content.truncate(length);
        Ok(content)
    }
}

/// The phone, once it is clear that it is the one that has read the code.
pub struct Phone<'a> {
    tunnel: Box<dyn Tunnel>,
    sends: Cipher,
    receives: Cipher,
    watcher: &'a dyn Watcher,
    pub info: Info,
}

fn receive(
    tunnel: &mut dyn Tunnel,
    watcher: &dyn Watcher,
    until: Option<Instant>,
) -> Result<Vec<u8>, Trouble> {
    loop {
        watcher.check()?;
        if let Some(message) = tunnel.receive(GLANCE)? {
            return Ok(message);
        }
        if until.is_some_and(|until| Instant::now() > until) {
            return Err(Trouble::Gone);
        }
    }
}

impl<'a> Phone<'a> {
    pub fn greet(
        mut tunnel: Box<dyn Tunnel>,
        code: &Code,
        place: &Place,
        watcher: &'a dyn Watcher,
    ) -> Result<Self, Trouble> {
        let until = Some(Instant::now() + PATIENCE);
        let mut noise = Noise::new(&place.key, &code.own.public_key());
        let once = crypto::new_key();
        let point = crypto::point(&once.public_key(), false);
        noise.add(&point);
        noise.mix(&point);
        tunnel.send([point, noise.proof()].concat())?;

        let answer = receive(&mut *tunnel, watcher, until)?;
        let (point, proof) = answer.split_at_checked(65).ok_or(Trouble::Strange)?;
        let other = PublicKey::from_sec1_bytes(point).map_err(|_| Trouble::Strange)?;
        noise.add(point);
        noise.mix(point);
        noise.mix(&crypto::agree(&once, &other));
        noise.mix(&crypto::agree(&code.own, &other));
        if !noise.is_proof(proof) {
            return Err(Trouble::Strange);
        }
        let [sends, receives] = noise.keys();
        let (sends, mut receives) = (Cipher::new(sends), Cipher::new(receives));

        // It begins by saying what it can do.
        let first = receive(&mut *tunnel, watcher, until)?;
        let first = match receives.open(&first) {
            Ok(first) => first,
            Err(_) => {
                receives.is_old = true;
                receives.open(&first)?
            }
        };
        let info = Value::read(&first).and_then(|first| Value::read(first.get(1)?.bytes()?));
        Ok(Self {
            tunnel,
            sends: Cipher {
                is_old: receives.is_old,
                ..sends
            },
            receives,
            watcher,
            info: Info::read(&info.ok_or(Trouble::Strange)?),
        })
    }
}

const GOODBYE: u8 = 0;
const CTAP: u8 = 1;

impl ctap::Channel for Phone<'_> {
    fn say(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble> {
        // The first version has no kinds of messages.
        let kind: &[u8] = if self.sends.is_old { &[] } else { &[CTAP] };
        let sealed = self.sends.seal(&[kind, message].concat())?;
        self.tunnel.send(sealed)?;
        loop {
            // The person takes as long as they want.
            let answer = receive(&mut *self.tunnel, self.watcher, None)?;
            let answer = self.receives.open(&answer)?;
            let answer = match answer.split_first() {
                _ if self.receives.is_old => &answer[..],
                Some((&CTAP, rest)) => rest,
                Some((&GOODBYE, _)) => return Err(Trouble::Gone),
                // For finding it without a code another time.
                Some(_) => continue,
                None => return Err(Trouble::Strange),
            };
            return match answer.split_first() {
                Some((0, rest)) => Ok(rest.to_vec()),
                Some((status, _)) => Err(Trouble::Status(*status)),
                None => Err(Trouble::Strange),
            };
        }
    }
}

impl Drop for Phone<'_> {
    /// Otherwise it waits for more.
    fn drop(&mut self) {
        if !self.sends.is_old
            && let Ok(sealed) = self.sends.seal(&[GOODBYE])
        {
            let _ = self.tunnel.send(sealed);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn names_of_servers() {
        // The last two are what Chromium makes of them.
        for (number, name) in [
            (0, Some("cable.ua5v.com")),
            (1, Some("cable.auth.com")),
            (2, None),
            (266, Some("cable.wufkweyy3uaxb.com")),
            (0xF980, Some("cable.my4kstlhndi4c.net")),
        ] {
            assert_eq!(server(number).as_deref(), name);
        }
    }

    #[test]
    fn bytes_as_digits() {
        assert_eq!(digits(&[]), "");
        assert_eq!(digits(&[255]), "255");
        assert_eq!(digits(&[1, 1]), "00257");
        assert_eq!(digits(&[0; 8]), "00000000000000000000");
        assert_eq!(digits(&[255; 7]), "72057594037927935");
    }

    #[test]
    fn what_others_say_is_ignored() {
        let code = Code::new(Wish::Use);
        for length in [0, 15, 16, 20, 21, 30] {
            assert_eq!(code.place(&vec![1; length]), None);
        }
    }

    #[test]
    fn ciphers() {
        for is_old in [false, true] {
            let cipher = || Cipher {
                is_old,
                ..Cipher::new([3; 32])
            };
            let (mut one, mut other) = (cipher(), cipher());
            for length in [0, 1, 31, 32, 33, 500] {
                let sealed = one.seal(&vec![9; length]).unwrap();
                assert_eq!(sealed.len() % 32, 16);
                assert_eq!(other.open(&sealed).unwrap(), vec![9; length]);
                // Not twice.
                assert!(other.open(&sealed).is_err());
            }
        }
    }

    /// The bytes that [`digits`] has written.
    fn bytes(digits: &str) -> Vec<u8> {
        let part = |part: &[u8]| {
            let length = [0, 0, 0, 1, 0, 2, 0, 0, 3, 0, 4, 0, 0, 5, 0, 6, 0, 7][part.len()];
            let number: u64 = std::str::from_utf8(part).unwrap().parse().unwrap();
            number.to_le_bytes()[..length].to_vec()
        };
        digits.as_bytes().chunks(17).flat_map(part).collect()
    }

    /// A phone that has read a code.
    pub struct FakePhone {
        code: Code,
        other: PublicKey,
        plain: [u8; 16],
    }

    impl FakePhone {
        pub fn read(text: &str) -> Self {
            let content = Value::read(&bytes(text.strip_prefix("FIDO:/").unwrap())).unwrap();
            let part = |name: i64| content.get(name).unwrap().bytes().unwrap();
            Self {
                other: PublicKey::from_sec1_bytes(part(0)).unwrap(),
                code: Code {
                    secret: part(1).try_into().unwrap(),
                    // Only the browser has it.
                    own: crypto::new_key(),
                    text: String::new(),
                },
                plain: [0, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 0xAB, 0xCD, 0xEF, 1, 0],
            }
        }

        /// What it says over Bluetooth.
        pub fn says(&self) -> Vec<u8> {
            let keys: [u8; 64] = self.code.derive(&[], 1);
            let sealed = crypto::encrypt_blocks(keys.first_chunk().unwrap(), [0; 16], &self.plain);
            let proof = crypto::hmac(&keys[32..], &sealed);
            [&sealed, &proof[..4]].concat()
        }

        /// Answers the first message of the browser, and says what comes after it.
        pub fn greet(&self, first: &[u8], info: &Value, is_old: bool) -> (Vec<Vec<u8>>, Talk) {
            let (point, proof) = first.split_at(65);
            let mut noise = Noise::new(&self.code.derive(&self.plain, 3), &self.other);
            noise.add(point);
            noise.mix(point);
            assert!(noise.is_proof(proof));
            let browser = PublicKey::from_sec1_bytes(point).unwrap();
            let own = crypto::new_key();
            let point = crypto::point(&own.public_key(), false);
            noise.add(&point);
            noise.mix(&point);
            noise.mix(&crypto::agree(&own, &browser));
            noise.mix(&crypto::agree(&own, &self.other));
            let first = [point, noise.proof()].concat();
            let [receives, sends] = noise.keys();
            let cipher = |key| Cipher {
                is_old,
                ..Cipher::new(key)
            };
            let mut talk = Talk {
                sends: cipher(sends),
                receives: cipher(receives),
            };
            let info = map([(1, Some(Value::Bytes(info.write())))]).write();
            let second = talk.sends.seal(&info).unwrap();
            (vec![first, second], talk)
        }
    }

    pub struct Talk {
        sends: Cipher,
        receives: Cipher,
    }

    impl Talk {
        /// None for a goodbye.
        pub fn answer(
            &mut self,
            sealed: &[u8],
            ask: impl FnOnce(&[u8]) -> Vec<u8>,
        ) -> Option<Vec<u8>> {
            let message = self.receives.open(sealed).unwrap();
            let (kind, message): (&[u8], _) = match (self.sends.is_old, message.split_first()?) {
                (true, _) => (&[], &message[..]),
                (false, (&CTAP, rest)) => (&[CTAP], rest),
                _ => return None,
            };
            Some(self.sends.seal(&[kind, &ask(message)].concat()).unwrap())
        }
    }
}
