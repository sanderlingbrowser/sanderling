//! What a browser says to a security key or a phone (CTAP 2), apart from how that gets there.
//! <https://fidoalliance.org/specs/fido-v2.1-ps-20210615/>

use sanderling_passkeys::{Attestation, Create, Known, Need};

use crate::cbor::{Value, map};
use crate::crypto::{self, Key};

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Trouble {
    /// The person or the page does not want it any more.
    Cancelled,
    /// The person went back to the choice of devices.
    Back,
    TooLate,
    /// The key was pulled out, or the phone has hung up.
    Gone,
    /// The device said no, by the numbers of CTAP.
    Status(u8),
    /// The answer makes no sense.
    Strange,
}

pub const EXCLUDED: u8 = 0x19;
pub const NO_SUCH_ALGORITHM: u8 = 0x26;
pub const DENIED: u8 = 0x27;
pub const FULL: u8 = 0x28;
pub const NONE_THERE: u8 = 0x2E;
pub const ACTION_TIMEOUT: u8 = 0x2F;
pub const NOT_ALLOWED: u8 = 0x30;
pub const PIN_WRONG: u8 = 0x31;
pub const PIN_BLOCKED: u8 = 0x32;
pub const PIN_AUTH_WRONG: u8 = 0x33;
pub const PIN_AUTH_BLOCKED: u8 = 0x34;
pub const PIN_POLICY: u8 = 0x37;
pub const FINGER_BLOCKED: u8 = 0x3C;
pub const FINGER_WRONG: u8 = 0x3F;

const MAKE: u8 = 1;
const GET: u8 = 2;
const INFO: u8 = 4;
const PIN: u8 = 6;
const NEXT: u8 = 8;
const SELECT: u8 = 0x0B;

/// Names may be this long.
const LONGEST_NAME: usize = 64;

/// A way to a device that takes one message after the other.
pub trait Channel {
    /// Returns what comes after the status, which was good.
    fn say(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble>;
}

fn ask(channel: &mut dyn Channel, command: u8, content: Option<Value>) -> Result<Value, Trouble> {
    let mut message = vec![command];
    message.extend(content.iter().flat_map(Value::write));
    let answer = channel.say(&message)?;
    if answer.is_empty() {
        return Ok(Value::Other);
    }
    Value::read(&answer).ok_or(Trouble::Strange)
}

/// What a device can do.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub is_newer: bool,
    /// Whether it can know passkeys by itself, so that nobody has to type a name.
    pub is_discoverable: bool,
    /// Whether it can look at a finger or the like. None if it cannot, false if no finger is known.
    pub finger: Option<bool>,
    /// Whether it has a PIN. None if it cannot have one.
    pub pin: Option<bool>,
    /// Whether it gives out tokens for one site and purpose.
    pub has_tokens: bool,
    pub always_verifies: bool,
    /// Whether it makes simple keys without its PIN.
    pub makes_unverified: bool,
    pub protects: bool,
    /// The newest that both know.
    pub protocol: Option<Protocol>,
    pub shortest_pin: usize,
    most_in_list: usize,
    longest_id: usize,
}

impl Info {
    pub fn read(value: &Value) -> Self {
        let options = value.get(4);
        let option = |name| options.and_then(|options| options.get(name)?.is_on());
        let has = |list, name| {
            let list = value.get(list).map_or(&[][..], Value::list);
            list.iter().any(|other| other.text() == Some(name))
        };
        let size = |name| {
            let number = value.get(name).and_then(Value::number)?;
            usize::try_from(number).ok().filter(|number| *number > 0)
        };
        let protocols = value.get(6).map_or(&[][..], Value::list);
        let knows = |number| protocols.iter().any(|it| it.number() == Some(number));
        let pin = option("clientPin");
        Self {
            is_newer: has(1, "FIDO_2_1") || has(1, "FIDO_2_2") || has(1, "FIDO_2_3"),
            is_discoverable: option("rk") == Some(true),
            finger: option("uv"),
            pin,
            has_tokens: option("pinUvAuthToken") == Some(true),
            always_verifies: option("alwaysUv") == Some(true),
            makes_unverified: option("makeCredUvNotRqd") == Some(true),
            protects: has(2, "credProtect"),
            protocol: if knows(2) {
                Some(Protocol::Two)
            } else if knows(1) || (pin.is_some() && protocols.is_empty()) {
                Some(Protocol::One)
            } else {
                None
            },
            shortest_pin: size(13).unwrap_or(4),
            most_in_list: size(7).unwrap_or(1),
            longest_id: size(8).unwrap_or(usize::MAX),
        }
    }

    /// Whether the device can already tell who uses it.
    pub fn can_verify(&self) -> bool {
        self.pin == Some(true) || self.finger == Some(true)
    }
}

pub fn info(channel: &mut dyn Channel) -> Result<Info, Trouble> {
    ask(channel, INFO, None).map(|value| Info::read(&value))
}

/// Waits until the person touches the device, if it has more to say than "yes".
pub fn select(channel: &mut dyn Channel, info: &Info) -> Result<(), Trouble> {
    if info.is_newer {
        return ask(channel, SELECT, None).map(|_| ());
    }
    // An older one tells what is wrong with this only after a touch.
    let entity = |id: Value| map([("id", Some(id)), ("name", Some("-".into()))]);
    let request = map([
        (1, Some(Value::Bytes(vec![0; 32]))),
        (2, Some(entity(".sanderling".into()))),
        (3, Some(entity(Value::Bytes(vec![1])))),
        (4, Some(algorithms(&[-7]))),
        (8, Some(Value::Bytes(Vec::new()))),
        (9, Some(1.into())),
    ]);
    match ask(channel, MAKE, Some(request)) {
        // That the PIN is missing or wrong.
        Err(Trouble::Status(0x31 | 0x33 | 0x35 | 0x36)) | Ok(_) => Ok(()),
        Err(trouble) => Err(trouble),
    }
}

// The PIN

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Protocol {
    One,
    Two,
}

/// A secret that only the browser and the device have.
struct Shared {
    protocol: Protocol,
    mac: Key,
    cipher: Key,
    /// Our half, for the device.
    own: Value,
}

impl Protocol {
    fn number(self) -> Value {
        match self {
            Self::One => 1.into(),
            Self::Two => 2.into(),
        }
    }

    fn sign(self, key: &[u8], message: &[u8]) -> Vec<u8> {
        match self {
            Self::One => crypto::hmac(key, message)[..16].to_vec(),
            Self::Two => crypto::hmac(key, message).to_vec(),
        }
    }

    fn derive(self, secret: &Key, own: Value) -> Shared {
        let (mac, cipher) = match self {
            Self::One => {
                let key = crypto::sha256(&[secret]);
                (key, key)
            }
            Self::Two => (
                crypto::hkdf(&[0; 32], secret, b"CTAP2 HMAC key"),
                crypto::hkdf(&[0; 32], secret, b"CTAP2 AES key"),
            ),
        };
        Shared {
            protocol: self,
            mac,
            cipher,
            own,
        }
    }
}

impl Shared {
    fn encrypt(&self, bytes: &[u8]) -> Vec<u8> {
        match self.protocol {
            Protocol::One => crypto::encrypt_blocks(&self.cipher, [0; 16], bytes),
            Protocol::Two => {
                let start = crypto::random();
                [
                    &start[..],
                    &crypto::encrypt_blocks(&self.cipher, start, bytes),
                ]
                .concat()
            }
        }
    }

    fn decrypt(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let (start, bytes) = match self.protocol {
            Protocol::One => ([0; 16], bytes),
            Protocol::Two => bytes
                .split_first_chunk()
                .map(|(start, rest)| (*start, rest))?,
        };
        (!bytes.is_empty() && bytes.len() % 16 == 0)
            .then(|| crypto::decrypt_blocks(&self.cipher, start, bytes))
    }
}

/// Agrees on a secret with the device.
fn share(channel: &mut dyn Channel, protocol: Protocol) -> Result<Shared, Trouble> {
    let request = map([(1, Some(protocol.number())), (2, Some(2.into()))]);
    let answer = ask(channel, PIN, Some(request))?;
    let other = answer.get(1).and_then(read_key).ok_or(Trouble::Strange)?;
    let own = crypto::new_key();
    let point = crypto::point(&own.public_key(), false);
    let key = cose(&point, -25);
    Ok(protocol.derive(&crypto::agree(&own, &other), key))
}

/// A key on the curve P-256, as COSE writes it. `point` is the long form.
pub fn cose(point: &[u8], algorithm: i64) -> Value {
    map([
        (1, Some(2.into())),
        (3, Some(algorithm.into())),
        (-1, Some(1.into())),
        (-2, Some(point[1..33].into())),
        (-3, Some(point[33..].into())),
    ])
}

fn read_key(value: &Value) -> Option<p256::PublicKey> {
    let part = |name| value.get(name)?.bytes().filter(|part| part.len() == 32);
    let point = [&[4], part(-2)?, part(-3)?].concat();
    p256::PublicKey::from_sec1_bytes(&point).ok()
}

/// Says that the person has shown who they are.
pub struct Token {
    protocol: Protocol,
    key: Vec<u8>,
}

/// For which site and for what, as far as the device can tell tokens apart.
pub struct Purpose<'a> {
    pub site: &'a str,
    pub makes: bool,
}

/// How many wrong PINs the device still takes.
pub fn tries_left(channel: &mut dyn Channel, protocol: Protocol) -> Option<u32> {
    let request = map([(1, Some(protocol.number())), (2, Some(1.into()))]);
    let answer = ask(channel, PIN, Some(request)).ok()?;
    answer.get(3)?.number()?.try_into().ok()
}

pub fn set_pin(channel: &mut dyn Channel, protocol: Protocol, pin: &str) -> Result<(), Trouble> {
    let shared = share(channel, protocol)?;
    let mut padded = [0; 64];
    padded[..pin.len()].copy_from_slice(pin.as_bytes());
    let sealed = shared.encrypt(&padded);
    let request = map([
        (1, Some(protocol.number())),
        (2, Some(3.into())),
        (3, Some(shared.own.clone())),
        (4, Some(Value::Bytes(protocol.sign(&shared.mac, &sealed)))),
        (5, Some(Value::Bytes(sealed))),
    ]);
    ask(channel, PIN, Some(request)).map(|_| ())
}

/// Asks the device for a token, with the PIN, or without one by looking at a finger.
pub fn token(
    channel: &mut dyn Channel,
    info: &Info,
    protocol: Protocol,
    pin: Option<&str>,
    purpose: &Purpose,
) -> Result<Token, Trouble> {
    let shared = share(channel, protocol)?;
    let pin = pin.map(|pin| shared.encrypt(&crypto::sha256(&[pin.as_bytes()])[..16]));
    let command = match (&pin, info.has_tokens) {
        (None, _) => 6,
        (Some(_), true) => 9,
        (Some(_), false) => 5,
    };
    // Looking for passkeys that are there already takes the right to use them.
    let rights = if purpose.makes { 3 } else { 2 };
    let request = map([
        (1, Some(protocol.number())),
        (2, Some(command.into())),
        (3, Some(shared.own.clone())),
        (6, pin.map(Value::Bytes)),
        (9, (command != 5).then(|| rights.into())),
        (10, (command != 5).then(|| purpose.site.into())),
    ]);
    let answer = ask(channel, PIN, Some(request))?;
    let sealed = answer.get(2).and_then(Value::bytes);
    let key = sealed
        .and_then(|sealed| shared.decrypt(sealed))
        .ok_or(Trouble::Strange)?;
    Ok(Token { protocol, key })
}

// Passkeys

/// How the person shows who they are.
pub enum Proof<'a> {
    None,
    Token(&'a Token),
    /// The device asks for it in the middle.
    Inside,
}

impl Proof<'_> {
    fn fields(&self, hash: &Key) -> (Option<Value>, Option<Value>) {
        match self {
            Self::Token(token) => (
                Some(Value::Bytes(token.protocol.sign(&token.key, hash))),
                Some(token.protocol.number()),
            ),
            _ => (None, None),
        }
    }

    fn option(&self) -> Option<Value> {
        matches!(self, Self::Inside).then(|| true.into())
    }
}

/// A new passkey, as the device says it.
pub struct Made {
    pub data: Vec<u8>,
    format: Value,
    statement: Value,
}

impl Made {
    pub fn new(data: Vec<u8>, format: &str, statement: Value) -> Self {
        Self {
            data,
            format: format.into(),
            statement,
        }
    }

    /// What the page gets. Without `says_model` nothing in it says who has made the device.
    pub fn attestation(&self, says_model: bool) -> Vec<u8> {
        let (format, statement) = match says_model {
            true => (self.format.clone(), self.statement.clone()),
            false => ("none".into(), Value::Map(Vec::new())),
        };
        let object = map([
            ("fmt", Some(format)),
            ("attStmt", Some(statement)),
            ("authData", Some(Value::Bytes(self.data.clone()))),
        ]);
        object.write()
    }

    pub fn id(&self) -> Option<Vec<u8>> {
        let (length, rest) = self.data.get(53..)?.split_first_chunk()?;
        let id = rest.get(..usize::from(u16::from_be_bytes(*length)))?;
        (self.data[32] & 0x40 != 0).then(|| id.to_vec())
    }
}

/// A passkey that was used.
#[derive(Clone, Debug, PartialEq)]
pub struct Used {
    pub id: Vec<u8>,
    pub data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user: Option<Vec<u8>>,
    /// What to call it if there are several.
    pub name: Option<String>,
    /// How many there are in all. Only the first says so.
    count: usize,
}

fn algorithms(numbers: &[i32]) -> Value {
    let kind = |number: &i32| {
        let number = Some(i64::from(*number).into());
        map([("alg", number), ("type", Some("public-key".into()))])
    };
    Value::List(numbers.iter().map(kind).collect())
}

fn list(ids: &[&[u8]]) -> Option<Value> {
    let entry = |id: &&[u8]| {
        map([
            ("id", Some((*id).into())),
            ("type", Some("public-key".into())),
        ])
    };
    (!ids.is_empty()).then(|| Value::List(ids.iter().map(entry).collect()))
}

/// Older keys refuse longer ones.
fn short(name: &str) -> Value {
    name[..name.floor_char_boundary(LONGEST_NAME)].into()
}

pub fn make(
    channel: &mut dyn Channel,
    info: &Info,
    site: &str,
    create: &Create,
    hash: &Key,
    excluded: &[&[u8]],
    proof: &Proof,
) -> Result<Made, Trouble> {
    let is_discoverable = wants_discoverable(info, create);
    let (signature, protocol) = proof.fields(hash);
    let site = map([
        ("id", Some(site.into())),
        ("name", Some(short(&create.site_name))),
    ]);
    let user = map([
        ("id", Some((&*create.user_id).into())),
        ("name", Some(short(&create.user_name))),
        ("displayName", Some(short(&create.display_name))),
    ]);
    // Without its PIN, a key that was found must not say what it is for.
    let extensions =
        (is_discoverable && info.protects).then(|| map([("credProtect", Some(2.into()))]));
    let options = map([
        ("rk", is_discoverable.then(|| true.into())),
        ("uv", proof.option()),
    ]);
    let request = map([
        (1, Some(hash[..].into())),
        (2, Some(site)),
        (3, Some(user)),
        (4, Some(algorithms(&create.algorithms))),
        (5, list(excluded)),
        (6, extensions),
        (
            7,
            Some(options).filter(|options| *options != Value::Map(Vec::new())),
        ),
        (8, signature),
        (9, protocol),
    ]);
    let answer = ask(channel, MAKE, Some(request))?;
    let data = answer.get(2).and_then(Value::bytes);
    let made = Made {
        data: data.ok_or(Trouble::Strange)?.to_vec(),
        format: answer.get(1).cloned().ok_or(Trouble::Strange)?,
        statement: answer.get(3).cloned().unwrap_or(Value::Map(Vec::new())),
    };
    made.id().map(|_| made).ok_or(Trouble::Strange)
}

pub fn wants_discoverable(info: &Info, create: &Create) -> bool {
    match create.discoverable {
        Need::Required => true,
        Need::Preferred => info.is_discoverable,
        Need::Discouraged => false,
    }
}

/// `touches` is false for finding out whether there is such a passkey, which takes no person.
pub fn get(
    channel: &mut dyn Channel,
    site: &str,
    hash: &Key,
    allowed: &[&[u8]],
    proof: &Proof,
    touches: bool,
) -> Result<Used, Trouble> {
    let (signature, protocol) = proof.fields(hash);
    let options = map([
        ("up", (!touches).then(|| false.into())),
        ("uv", proof.option().filter(|_| touches)),
    ]);
    let request = map([
        (1, Some(site.into())),
        (2, Some(hash[..].into())),
        (3, list(allowed)),
        (
            5,
            Some(options).filter(|options| *options != Value::Map(Vec::new())),
        ),
        (6, signature),
        (7, protocol),
    ]);
    let answer = ask(channel, GET, Some(request))?;
    used(&answer, allowed).ok_or(Trouble::Strange)
}

/// The others, if the device knows several for the site.
pub fn others(channel: &mut dyn Channel, first: &Used) -> Result<Vec<Used>, Trouble> {
    // No key has room for more.
    (1..first.count.min(1000))
        .map(|_| used(&ask(channel, NEXT, None)?, &[]).ok_or(Trouble::Strange))
        .collect()
}

fn used(answer: &Value, allowed: &[&[u8]]) -> Option<Used> {
    let id = answer.get(1).and_then(|it| it.get("id")?.bytes());
    let only = || (allowed.len() == 1).then(|| allowed[0]);
    let user = answer.get(4);
    let text = |name| {
        let text = user.and_then(|user| user.get(name)?.text());
        text.filter(|text| !text.is_empty()).map(str::to_owned)
    };
    Some(Used {
        id: id.or_else(only)?.to_vec(),
        data: answer.get(2)?.bytes()?.to_vec(),
        signature: answer.get(3)?.bytes()?.to_vec(),
        user: user.and_then(|user| Some(user.get("id")?.bytes()?.to_vec())),
        name: text("name").or_else(|| text("displayName")),
        count: answer
            .get(5)
            .and_then(Value::number)
            .and_then(|count| count.try_into().ok())
            .unwrap_or(1),
    })
}

/// The first of these passkeys that the device has. It takes only a few at once.
pub fn find<'a>(
    channel: &mut dyn Channel,
    info: &Info,
    site: &str,
    known: &'a [Known],
    proof: &Proof,
) -> Result<Option<&'a [u8]>, Trouble> {
    let ids: Vec<&[u8]> = known
        .iter()
        .map(|known| &*known.id)
        .filter(|id| id.len() <= info.longest_id)
        .collect();
    for part in ids.chunks(info.most_in_list.min(8)) {
        // The signature is thrown away, so what it is for must mean nothing.
        match get(channel, site, &crypto::random(), part, proof, false) {
            Ok(used) => return Ok(part.iter().find(|id| **id == used.id).copied()),
            Err(Trouble::Status(NONE_THERE)) => {}
            Err(trouble) => return Err(trouble),
        }
    }
    Ok(None)
}

pub fn says_model(create: &Create) -> bool {
    create.attestation == Attestation::Direct
}

#[cfg(test)]
pub mod tests {
    use p256::SecretKey;
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{Signature, SigningKey};

    use super::*;

    #[test]
    fn what_a_key_can_do() {
        let info = map([
            (
                1,
                Some(Value::List(vec!["U2F_V2".into(), "FIDO_2_1".into()])),
            ),
            (2, Some(Value::List(vec!["credProtect".into()]))),
            (
                4,
                Some(map([
                    ("rk", Some(true.into())),
                    ("clientPin", Some(false.into())),
                    ("pinUvAuthToken", Some(true.into())),
                ])),
            ),
            (6, Some(Value::List(vec![2.into(), 1.into()]))),
            (7, Some(8.into())),
        ]);
        let info = Info::read(&info);
        assert!(info.is_newer && info.protects && info.is_discoverable && info.has_tokens);
        assert_eq!((info.pin, info.finger), (Some(false), None));
        assert_eq!((info.protocol, info.most_in_list), (Some(Protocol::Two), 8));
        assert!(!info.can_verify());
        // Nothing at all.
        assert_eq!(Info::read(&Value::Other).protocol, None);
    }

    #[test]
    fn secrets() {
        for protocol in [Protocol::One, Protocol::Two] {
            let shared = protocol.derive(&[5; 32], Value::Other);
            let sealed = shared.encrypt(&[7; 32]);
            assert_eq!(shared.decrypt(&sealed), Some(vec![7; 32]));
            assert_eq!(shared.decrypt(&sealed[..sealed.len() - 1]), None);
            assert_eq!(shared.decrypt(&[]), None);
        }
    }

    #[test]
    fn secrets_as_others_make_them() {
        // By python-fido2, which wrote zeros or this before it.
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let one = Protocol::One.derive(&[5; 32], Value::Other);
        assert_eq!(
            hex(&one.encrypt(&[7; 32])),
            "514f274df703cf65b32c393b0b29dc6551c8b0e16f44588e80f413a91110eb89"
        );
        assert_eq!(
            hex(&Protocol::One.sign(&one.mac, b"hello")),
            "df889284c7efdc27c2b30873e8cec5a9"
        );
        let two = Protocol::Two.derive(&[5; 32], Value::Other);
        let sealed = [
            [9; 16],
            0x955E_A3DE_9F56_D591_7699_0F27_FDDA_C74D_u128.to_be_bytes(),
            0xD45D_1FA1_0E32_B45A_91AD_C4B2_24D0_1734_u128.to_be_bytes(),
        ]
        .concat();
        assert_eq!(two.decrypt(&sealed), Some(vec![7; 32]));
        assert_eq!(
            hex(&Protocol::Two.sign(&two.mac, b"hello")),
            "fb807fa399c0edad759ed0623d4f04c6c113f1b2691908ecf782198aa7089709"
        );
    }

    #[test]
    fn long_names() {
        let name = "ä".repeat(40);
        assert_eq!(short(&name).text(), Some(&*"ä".repeat(32)));
    }

    struct Passkey {
        site: String,
        id: Vec<u8>,
        user: Value,
        is_discoverable: bool,
        secret: SigningKey,
    }

    /// A security key, or what answers on a phone.
    pub struct Device {
        pub pin: Option<String>,
        pub tries: i64,
        pub version: &'static str,
        pub looks_at_finger: bool,
        /// What was asked of it, by number.
        pub asked: Vec<u8>,
        /// That of a key which is only for U2F.
        pub old: SigningKey,
        own: SecretKey,
        token: Key,
        passkeys: Vec<Passkey>,
        next: Vec<Vec<u8>>,
    }

    impl Device {
        pub fn new() -> Self {
            Self {
                pin: None,
                tries: 8,
                version: "FIDO_2_1",
                looks_at_finger: false,
                asked: Vec::new(),
                old: crypto::new_key().into(),
                own: crypto::new_key(),
                token: crypto::random(),
                passkeys: Vec::new(),
                next: Vec::new(),
            }
        }

        pub fn info(&self) -> Value {
            let pin = (!self.looks_at_finger).then(|| self.pin.is_some().into());
            map([
                (1, Some(Value::List(vec![self.version.into()]))),
                (2, Some(Value::List(vec!["credProtect".into()]))),
                (3, Some(Value::Bytes(vec![0xAA; 16]))),
                (
                    4,
                    Some(map([
                        ("rk", Some(true.into())),
                        ("uv", self.looks_at_finger.then(|| true.into())),
                        ("clientPin", pin),
                        (
                            "pinUvAuthToken",
                            (!self.looks_at_finger).then(|| true.into()),
                        ),
                    ])),
                ),
                (6, Some(Value::List(vec![2.into()]))),
                (7, Some(2.into())),
            ])
        }

        pub fn sign_old(&self, message: &[u8]) -> Vec<u8> {
            let signature: Signature = self.old.sign(message);
            signature.to_der().as_bytes().to_vec()
        }

        /// The status and what comes after it.
        pub fn answer(&mut self, message: &[u8]) -> Vec<u8> {
            self.asked.push(message[0]);
            let content = Value::read(&message[1..]).unwrap_or(Value::Other);
            let answer = match message[0] {
                INFO => Ok(self.info()),
                PIN => self.pin(&content),
                MAKE => self.make(&content),
                GET => self.get(&content),
                NEXT => return self.next.pop().unwrap_or(vec![NOT_ALLOWED]),
                SELECT => return vec![0],
                _ => Err(1),
            };
            match answer {
                Ok(Value::Other) => vec![0],
                Ok(value) => [vec![0], value.write()].concat(),
                Err(status) => vec![status],
            }
        }

        fn pin(&mut self, content: &Value) -> Result<Value, u8> {
            let bytes = |name| content.get(name).and_then(Value::bytes);
            let shared = content.get(3).and_then(read_key);
            let shared = shared
                .map(|other| Protocol::Two.derive(&crypto::agree(&self.own, &other), Value::Other));
            match content.get(2).and_then(Value::number) {
                Some(1) => Ok(map([(3, Some(self.tries.into()))])),
                Some(2) => {
                    let point = crypto::point(&self.own.public_key(), false);
                    Ok(map([(1, Some(cose(&point, -25)))]))
                }
                Some(3) => {
                    let (shared, sealed) = (shared.ok_or(1)?, bytes(5).ok_or(1)?);
                    if bytes(4) != Some(&*Protocol::Two.sign(&shared.mac, sealed)) {
                        return Err(PIN_AUTH_WRONG);
                    }
                    let pin = shared.decrypt(sealed).ok_or(1)?;
                    let end = pin.iter().position(|byte| *byte == 0).ok_or(1)?;
                    self.pin = Some(String::from_utf8(pin[..end].to_vec()).map_err(|_| 1)?);
                    Ok(Value::Other)
                }
                Some(9) => {
                    let (shared, pin) = (shared.ok_or(1)?, self.pin.as_ref().ok_or(0x35)?);
                    if content.get(10).and_then(Value::text).is_none() {
                        return Err(1);
                    }
                    let typed = bytes(6)
                        .and_then(|sealed| shared.decrypt(sealed))
                        .ok_or(1)?;
                    if typed != crypto::sha256(&[pin.as_bytes()])[..16] {
                        self.tries -= 1;
                        return Err(if self.tries == 0 {
                            PIN_BLOCKED
                        } else {
                            PIN_WRONG
                        });
                    }
                    self.tries = 8;
                    Ok(map([(2, Some(Value::Bytes(shared.encrypt(&self.token))))]))
                }
                _ => Err(1),
            }
        }

        /// Whether the person has shown who they are.
        fn is_known(
            &self,
            hash: &[u8],
            signature: Option<&Value>,
            options: Option<&Value>,
        ) -> Result<bool, u8> {
            if let Some(signature) = signature {
                let right = Protocol::Two.sign(&self.token, hash);
                return if signature.bytes() == Some(&right) {
                    Ok(true)
                } else {
                    Err(PIN_AUTH_WRONG)
                };
            }
            let inside = options.and_then(|options| options.get("uv")?.is_on()) == Some(true);
            if inside && !self.looks_at_finger {
                return Err(0x2C);
            }
            Ok(inside)
        }

        fn data(site: &str, flags: u8) -> Vec<u8> {
            [
                &crypto::sha256(&[site.as_bytes()])[..],
                &[flags, 0, 0, 0, 9],
            ]
            .concat()
        }

        fn make(&mut self, content: &Value) -> Result<Value, u8> {
            let hash = content.get(1).and_then(Value::bytes).ok_or(0x14)?;
            if content.get(8).is_some_and(|it| it.bytes() == Some(&[])) {
                return Err(0x31);
            }
            let site = content
                .get(2)
                .and_then(|it| it.get("id")?.text())
                .ok_or(0x14)?;
            let options = content.get(7);
            let is_known = self.is_known(hash, content.get(8), options)?;
            if self.pin.is_some() && !is_known {
                return Err(0x36);
            }
            let excluded = content.get(5).map_or(&[][..], Value::list);
            if self.passkeys.iter().any(|it| {
                let is_it = |other: &Value| other.get("id").and_then(Value::bytes) == Some(&it.id);
                it.site == site && excluded.iter().any(is_it)
            }) {
                return Err(EXCLUDED);
            }
            let secret = crypto::new_key();
            let id = crypto::random::<20>().to_vec();
            let mut data = Self::data(site, 0x41 | u8::from(is_known) << 2);
            data.extend([0xAA; 16]);
            data.extend([0, 20]);
            data.extend(&id);
            data.extend(cose(&crypto::point(&secret.public_key(), false), -7).write());
            self.passkeys.push(Passkey {
                site: site.into(),
                id,
                user: content.get(3).cloned().ok_or(0x14)?,
                is_discoverable: options.and_then(|it| it.get("rk")?.is_on()) == Some(true),
                secret: secret.into(),
            });
            Ok(map([
                (1, Some("packed".into())),
                (2, Some(Value::Bytes(data))),
                (3, Some(map([("alg", Some((-7).into()))]))),
            ]))
        }

        fn get(&mut self, content: &Value) -> Result<Value, u8> {
            let hash = content.get(2).and_then(Value::bytes).ok_or(0x14)?;
            let site = content.get(1).and_then(Value::text).ok_or(0x14)?;
            let options = content.get(5);
            let is_known = self.is_known(hash, content.get(6), options)?;
            let touches = options.and_then(|it| it.get("up")?.is_on()) != Some(false);
            let allowed = content.get(3).map(Value::list);
            if allowed.is_some_and(|allowed| allowed.len() > 2) {
                return Err(0x15);
            }
            let found = self.passkeys.iter().rev().filter(|it| {
                let is_it = |other: &Value| other.get("id").and_then(Value::bytes) == Some(&it.id);
                it.site == site && allowed.map_or(it.is_discoverable, |list| list.iter().any(is_it))
            });
            let data = Self::data(site, u8::from(touches) | u8::from(is_known) << 2);
            let found: Vec<_> = found.take(if allowed.is_some() { 1 } else { 99 }).collect();
            let answer = |it: &&Passkey, count: Option<Value>| {
                let signature: Signature = it.secret.sign(&[&data[..], hash].concat());
                map([
                    (
                        1,
                        Some(map([
                            ("id", Some((&*it.id).into())),
                            ("type", Some("public-key".into())),
                        ])),
                    ),
                    (2, Some((&*data).into())),
                    (3, Some(signature.to_der().as_bytes().into())),
                    (4, it.is_discoverable.then(|| it.user.clone())),
                    (5, count),
                ])
            };
            let first = found.first().ok_or(NONE_THERE)?;
            let count = (found.len() > 1).then(|| (found.len() as i64).into());
            let first = answer(first, count);
            self.next = (found.iter().skip(1).rev())
                .map(|it| [vec![0], answer(it, None).write()].concat())
                .collect();
            Ok(first)
        }
    }
}
