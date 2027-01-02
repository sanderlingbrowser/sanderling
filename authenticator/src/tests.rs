//! Whole rounds with keys and phones that are played here, and a person who answers each step.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use sanderling_passkeys::*;

use crate::cbor::Value;
use crate::ctap::tests::Device as Inside;
use crate::phone::tests::{FakePhone, Talk};
use crate::{
    Asking, Icon, NoRadio, Outside, Piece, Plugged, Radio, Reply, Step, Store, Trouble, Tunnel,
    Verified, Wire, crypto,
};

type Shared<T> = Arc<Mutex<T>>;

// A key that is plugged in

struct Plug {
    device: Shared<Inside>,
    received: Vec<u8>,
    length: usize,
    command: u8,
    answers: VecDeque<Piece>,
    /// Only for U2F.
    is_old: bool,
    is_touched: bool,
}

fn pieces(channel: [u8; 4], command: u8, message: &[u8]) -> Vec<Piece> {
    let (first, rest) = message.split_at(message.len().min(57));
    let length = (message.len() as u16).to_be_bytes();
    let head = [&channel[..], &[0x80 | command], &length, first].concat();
    let rest = rest.chunks(59).enumerate();
    let rest = rest.map(|(number, part)| [&channel[..], &[number as u8], part].concat());
    std::iter::once(head)
        .chain(rest)
        .map(|mut piece| {
            piece.resize(64, 0);
            piece.try_into().unwrap()
        })
        .collect()
}

impl Plug {
    fn u2f(&mut self, message: &[u8]) -> Vec<u8> {
        let mut device = self.device.lock().unwrap();
        // The person touches it when it is asked the second time.
        if message[2] == 3 && !std::mem::replace(&mut self.is_touched, true) {
            return vec![0x69, 0x85];
        }
        let content = &message[7..message.len() - 2];
        let site = crypto::sha256(&[b"example.com"]);
        match (message[1], message[2]) {
            (1, 3) => {
                assert_eq!(content[32..], site);
                let key = device.old.verifying_key().to_sec1_point(false);
                let certificate = [0x30, 0x82, 0, 2, 9, 9];
                let sealed = [&[5], key.as_bytes(), &[3, 7, 7, 7], &certificate, &[1; 70]];
                [sealed.concat(), vec![0x90, 0]].concat()
            }
            (2, how) => {
                if content[32..64] != site || content[64..] != [3, 7, 7, 7] {
                    return vec![0x6A, 0x80];
                }
                if how == 7 {
                    return vec![0x69, 0x85];
                }
                device.asked.push(2);
                let count = [1, 0, 0, 0, 5];
                let signature = device.sign_old(&[&site[..], &count, &content[..32]].concat());
                [&count[..], &signature, &[0x90, 0]].concat()
            }
            _ => vec![0x6D, 0],
        }
    }
}

impl Wire for Plug {
    fn write(&mut self, piece: &Piece) -> io::Result<()> {
        let channel: [u8; 4] = piece[..4].try_into().unwrap();
        if piece[4] & 0x80 != 0 {
            self.command = piece[4] & 0x7F;
            self.length = usize::from(u16::from_be_bytes([piece[5], piece[6]]));
            self.received = piece[7..].to_vec();
        } else {
            self.received.extend(&piece[5..]);
        }
        if self.received.len() < self.length {
            return Ok(());
        }
        let mut message = std::mem::take(&mut self.received);
        message.truncate(self.length);
        // That of another program.
        self.answers.extend(pieces([9; 4], 0x10, &[1; 100]));
        let answer = match self.command {
            0x06 => {
                let knows = if self.is_old { 0 } else { 4 };
                [&message[..], &[1, 2, 3, 4, 2, 0, 0, 0, knows]].concat()
            }
            0x10 => {
                // Blinks first.
                self.answers.extend(pieces(channel, 0x3B, &[2]));
                self.device.lock().unwrap().answer(&message)
            }
            0x03 => self.u2f(&message),
            _ => return Ok(()),
        };
        self.answers.extend(pieces(channel, self.command, &answer));
        Ok(())
    }

    fn read(&mut self, patience: Duration) -> io::Result<Option<Piece>> {
        if self.answers.is_empty() {
            thread::sleep(patience.min(Duration::from_millis(5)));
        }
        Ok(self.answers.pop_front())
    }
}

// A phone

struct Ear(Shared<Receiver<Vec<u8>>>);

impl Radio for Ear {
    fn listen(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, NoRadio> {
        Ok(self.0.lock().unwrap().recv_timeout(patience).ok())
    }
}

struct Line {
    phone: FakePhone,
    talk: Option<Talk>,
    device: Shared<Inside>,
    is_old: bool,
    answers: VecDeque<Vec<u8>>,
}

impl Tunnel for Line {
    fn send(&mut self, message: Vec<u8>) -> Result<(), Trouble> {
        let mut device = self.device.lock().unwrap();
        match &mut self.talk {
            None => {
                let (answers, talk) = self.phone.greet(&message, &device.info(), self.is_old);
                self.answers.extend(answers);
                self.talk = Some(talk);
            }
            Some(talk) => self
                .answers
                .extend(talk.answer(&message, |it| device.answer(it))),
        }
        Ok(())
    }

    fn receive(&mut self, _: Duration) -> Result<Option<Vec<u8>>, Trouble> {
        Ok(self.answers.pop_front())
    }
}

/// A computer with its devices.
#[derive(Clone)]
struct World {
    key: Shared<Inside>,
    keys: usize,
    is_old_key: bool,
    phone: Shared<Inside>,
    is_old_phone: bool,
    file: Option<Arc<Temporary>>,
    verified: Verified,
    says: Shared<Sender<Vec<u8>>>,
    hears: Shared<Receiver<Vec<u8>>>,
    code: Shared<String>,
}

impl World {
    fn new() -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        sanderling_vault::start_with([7; 32], true);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sanderling-passkeys-{}-{number}.json", std::process::id());
        let (says, hears) = channel();
        let mut phone = Inside::new();
        phone.looks_at_finger = true;
        Self {
            key: Arc::new(Mutex::new(Inside::new())),
            keys: 1,
            is_old_key: false,
            phone: Arc::new(Mutex::new(phone)),
            is_old_phone: false,
            file: Some(Arc::new(Temporary(std::env::temp_dir().join(name)))),
            verified: Verified::Unable,
            says: Arc::new(Mutex::new(says)),
            hears: Arc::new(Mutex::new(hears)),
            code: Shared::default(),
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.file.as_ref().unwrap().0).unwrap()
    }

    /// Asks, and answers each step with what belongs to a part of its text.
    fn ask(
        &self,
        request: &Request,
        says: &[(&str, Reply)],
    ) -> (Result<Answer, Refusal>, Vec<Step>) {
        let asking = Asking::new(request, Box::new(self.clone()), Box::new(|| {}));
        let mut says = VecDeque::from(says.to_vec());
        let mut steps = Vec::new();
        let answer = thread::scope(|scope| {
            let answer = scope.spawn(|| asking.ask(request, "https://example.com"));
            let mut known = 0;
            while !answer.is_finished() {
                thread::sleep(Duration::from_millis(1));
                let Some((number, step)) = asking.step(known) else {
                    continue;
                };
                known = number;
                steps.push(step.clone());
                if let Some(code) = &step.code {
                    self.code.lock().unwrap().clone_from(code);
                    let phone = FakePhone::read(code);
                    let says = self.says.lock().unwrap();
                    // That of another person, and then the right one.
                    says.send(vec![3; 20]).unwrap();
                    says.send(phone.says()).unwrap();
                }
                if step.rows.is_empty() && step.confirm.is_none() {
                    continue;
                }
                let is_it = says
                    .front()
                    .is_some_and(|(text, _)| step.text.contains(text));
                match says.pop_front() {
                    Some((_, reply)) if is_it => asking.answer(number, reply),
                    expected => {
                        asking.cancel();
                        panic!("{step:?} instead of {expected:?}");
                    }
                }
            }
            answer.join().unwrap()
        });
        assert!(says.is_empty(), "never asked: {says:?}, but {steps:?}");
        (answer, steps)
    }

    fn make(&self, create: Create, says: &[(&str, Reply)]) -> Answer {
        self.make_known(Need::Preferred, create, says)
    }

    fn make_known(&self, need: Need, create: Create, says: &[(&str, Reply)]) -> Answer {
        let request = request(need, Kind::Create(Box::new(create)));
        self.ask(&request, says).0.unwrap()
    }
}

/// Goes away with the last world that uses it.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Outside for World {
    fn tunnel(&self, address: &str) -> Option<Box<dyn Tunnel>> {
        let (_, tunnel) = address.split_once("wss://cable.auth.com/cable/connect/ABCDEF/")?;
        assert_eq!(tunnel.len(), 32);
        Some(Box::new(Line {
            phone: FakePhone::read(&self.code.lock().unwrap()),
            talk: None,
            device: self.phone.clone(),
            is_old: self.is_old_phone,
            answers: VecDeque::new(),
        }))
    }

    fn file(&self) -> Option<PathBuf> {
        self.file.as_ref().map(|file| file.0.clone())
    }

    fn keys(&self) -> Vec<Plugged> {
        let plug = |_| {
            Plugged::Key(Box::new(Plug {
                device: self.key.clone(),
                received: Vec::new(),
                length: 0,
                command: 0,
                answers: VecDeque::new(),
                is_old: self.is_old_key,
                is_touched: false,
            }))
        };
        (0..self.keys).map(plug).collect()
    }

    fn radio(&self) -> Result<Box<dyn Radio>, NoRadio> {
        Ok(Box::new(Ear(self.hears.clone())))
    }

    fn verify(&self, _: &str, _: &dyn Fn() -> bool) -> Verified {
        self.verified
    }
}

// What sites want

fn request(verification: Need, kind: Kind) -> Request {
    Request {
        site: "example.com".into(),
        challenge: vec![1, 2, 3],
        timeout: 1000,
        verification,
        kind,
    }
}

fn create(name: &str) -> Create {
    Create {
        site_name: "Example".into(),
        user_id: name.into(),
        user_name: name.into(),
        display_name: String::new(),
        algorithms: vec![-7, -257],
        excluded: Vec::new(),
        device: Device::Any,
        discoverable: Need::Required,
        attestation: Attestation::None,
    }
}

fn known(answer: &Answer) -> Known {
    Known {
        id: answer.id.clone(),
        transports: Vec::new(),
    }
}

fn using(allowed: Vec<Known>) -> Request {
    let app_id = None;
    request(Need::Preferred, Kind::Use { allowed, app_id })
}

/// Checks a signature as the site does.
fn is_right(made: &Answer, used: &Answer) -> bool {
    let AnswerKind::Created { attestation, .. } = &made.kind else {
        panic!("not made");
    };
    let data = Value::read(attestation).unwrap();
    assert_eq!(
        data.get("authData").unwrap().bytes(),
        Some(&*made.authenticator_data)
    );
    let key = Value::read(&made.authenticator_data[55 + made.id.len()..]).unwrap();
    let part = |name: i64| key.get(name).unwrap().bytes().unwrap();
    let key = VerifyingKey::from_sec1_bytes(&[&[4], part(-2), part(-3)].concat()).unwrap();
    let AnswerKind::Used { signature, .. } = &used.kind else {
        panic!("not used");
    };
    let signature = Signature::from_der(signature).unwrap();
    let hash = crypto::sha256(&[&used.client_data]);
    used.id == made.id
        && used.authenticator_data[..32] == crypto::sha256(&[b"example.com"])
        && key
            .verify(&[&used.authenticator_data[..], &hash].concat(), &signature)
            .is_ok()
}

fn user(answer: &Answer) -> Option<&[u8]> {
    match &answer.kind {
        AnswerKind::Used { user_id, .. } => user_id.as_deref(),
        AnswerKind::Created { .. } => None,
    }
}

const WHERE: &str = "Where should";
const WHICH: &str = "Where is your";
const PHONE: usize = 1;
const KEY: usize = 2;

fn typed(text: &str) -> Reply {
    Reply::Typed(text.into())
}

#[test]
fn on_this_computer() {
    let world = World::new();
    let made = world.make(
        create("ann"),
        &[
            (WHERE, Reply::Row(0)),
            ("Choose a PIN", typed("123")),
            ("at least 4", typed("1234")),
            ("again", typed("1235")),
            ("two different", typed("1234")),
            ("again", typed("1234")),
        ],
    );
    assert_eq!(made.is_own_device, Some(true));
    assert_eq!(made.authenticator_data[32], 0x45);
    // Nobody can read it in the file.
    let file = std::fs::read(&world.file.as_ref().unwrap().0).unwrap();
    assert!(sanderling_vault::is_sealed(&file));
    // The name can be left to the browser.
    let (used, steps) = world.ask(
        &using(Vec::new()),
        &[
            (WHICH, Reply::Row(0)),
            ("Type your PIN", typed("0000")),
            ("7 more tries", typed("1234")),
        ],
    );
    let used = used.unwrap();
    assert!(is_right(&made, &used));
    assert_eq!(user(&used), Some(&b"ann"[..]));
    assert_eq!(
        steps[0].rows[0],
        (Icon::Computer, "ann (on this computer)".into())
    );
    assert_eq!(world.store().tries_left(), 8);

    // The Mac asks by itself.
    let mac = World {
        verified: Verified::Yes,
        ..world.clone()
    };
    let (used, _) = mac.ask(&using(vec![known(&made)]), &[(WHICH, Reply::Row(0))]);
    assert!(is_right(&made, &used.unwrap()));

    // Not twice for the same account.
    let twice = Create {
        excluded: vec![known(&made)],
        ..create("ann")
    };
    let twice = request(Need::Preferred, Kind::Create(Box::new(twice)));
    let says = [(WHERE, Reply::Row(0)), ("already", Reply::Confirm)];
    assert_eq!(
        world.ask(&twice, &says).0.unwrap_err(),
        Refusal::InvalidState
    );

    world.store().remove(&made.id).unwrap();
    assert!(world.store().all().is_empty() && !world.store().has_pin());
}

#[test]
fn a_wrong_pin_ends_it() {
    let world = World::new();
    let store = world.store();
    store.set_pin("1234").unwrap();
    for _ in 0..8 {
        assert_ne!(store.check_pin("4321").unwrap(), crate::own::Checked::Right);
    }
    assert_ne!(store.check_pin("1234").unwrap(), crate::own::Checked::Right);
}

#[test]
fn none_are_kept_in_private_windows() {
    let world = World {
        file: None,
        ..World::new()
    };
    let (answer, steps) = world.ask(
        &request(Need::Preferred, Kind::Create(Box::new(create("ann")))),
        &[(WHERE, Reply::Row(1))],
    );
    answer.unwrap();
    let rows: Vec<_> = steps[0].rows.iter().map(|row| row.0).collect();
    assert_eq!(rows, [Icon::Phone, Icon::Key]);
}

#[test]
fn security_keys() {
    let world = World::new();
    // It gets a PIN first.
    let ann = world.make_known(
        Need::Required,
        create("ann"),
        &[
            (WHERE, Reply::Row(KEY)),
            ("Choose a PIN", typed("2468")),
            ("again", typed("2468")),
        ],
    );
    assert_eq!(world.key.lock().unwrap().pin.as_deref(), Some("2468"));
    assert_eq!(
        (ann.is_own_device, ann.authenticator_data[32]),
        (Some(false), 0x45)
    );
    let ben = world.make(
        create("ben"),
        &[
            (WHERE, Reply::Row(KEY)),
            ("Type the PIN", typed("1111")),
            ("7 more tries", typed("2468")),
        ],
    );
    // There are two to choose from.
    let (used, steps) = world.ask(
        &using(Vec::new()),
        &[
            (WHICH, Reply::Row(1)),
            ("Type the PIN", typed("2468")),
            ("Which account", Reply::Row(1)),
        ],
    );
    let used = used.unwrap();
    assert!(is_right(&ann, &used) && !is_right(&ben, &used));
    assert_eq!(user(&used), Some(&b"ann"[..]));
    let rows = &steps
        .iter()
        .rfind(|step| !step.rows.is_empty())
        .unwrap()
        .rows;
    assert_eq!(rows[0], (Icon::Person, "ben".into()));
    assert!(steps.iter().any(|step| step.text.contains("Touch")));

    // The site knows more than fit into one message.
    let mut all: Vec<_> = (0..5)
        .map(|id| Known {
            id: vec![id; 9],
            transports: vec!["usb".into()],
        })
        .collect();
    all.push(Known {
        transports: vec!["usb".into()],
        ..known(&ben)
    });
    let (used, _) = world.ask(&using(all.clone()), &[("Type the PIN", typed("2468"))]);
    assert!(is_right(&ben, &used.unwrap()));

    // Made already, and not there.
    let again = request(
        Need::Preferred,
        Kind::Create(Box::new(Create {
            excluded: all.clone(),
            device: Device::Other,
            ..create("ben")
        })),
    );
    let says = [
        (WHERE, Reply::Row(1)),
        ("Type the PIN", typed("2468")),
        ("already", Reply::Confirm),
    ];
    assert_eq!(
        world.ask(&again, &says).0.unwrap_err(),
        Refusal::InvalidState
    );
    all.pop();
    let asking = Asking::new(
        &using(all.clone()),
        Box::new(world.clone()),
        Box::new(|| {}),
    );
    thread::scope(|scope| {
        let answer = scope.spawn(|| asking.ask(&using(all.clone()), "https://example.com"));
        let mut known = 0;
        while !answer.is_finished() {
            thread::sleep(Duration::from_millis(1));
            if let Some((number, step)) = asking.step(known) {
                known = number;
                match &*step.text {
                    "Type the PIN of your security key." => asking.answer(number, typed("2468")),
                    "There is no passkey for this site on this security key." => asking.cancel(),
                    _ => {}
                }
            }
        }
        assert_eq!(answer.join().unwrap().unwrap_err(), Refusal::NotAllowed);
    });
}

#[test]
fn several_keys_at_once() {
    for version in ["FIDO_2_1", "FIDO_2_0"] {
        let world = World {
            keys: 2,
            ..World::new()
        };
        world.key.lock().unwrap().version = version;
        world.key.lock().unwrap().pin = Some("2468".into());
        let says = [(WHERE, Reply::Row(KEY)), ("Type the PIN", typed("2468"))];
        world.make(create("ann"), &says);
        let asked = world.key.lock().unwrap().asked.clone();
        assert!(asked.contains(&if version == "FIDO_2_1" { 0x0B } else { 1 }));
    }
}

#[test]
fn keys_for_the_second_step() {
    let world = World {
        is_old_key: true,
        ..World::new()
    };
    let create = Create {
        discoverable: Need::Discouraged,
        ..create("ann")
    };
    let made = world.make(create, &[(WHERE, Reply::Row(KEY))]);
    assert_eq!(made.id, [7; 3]);
    let usb = Known {
        transports: vec!["usb".into()],
        ..known(&made)
    };
    let (used, _) = world.ask(&using(vec![usb]), &[]);
    assert!(is_right(&made, &used.unwrap()));
}

#[test]
fn phones() {
    for is_old_phone in [false, true] {
        let world = World {
            is_old_phone,
            ..World::new()
        };
        let made = world.make(create("ann"), &[(WHERE, Reply::Row(PHONE))]);
        assert_eq!(
            (made.is_own_device, made.authenticator_data[32]),
            (Some(false), 0x45)
        );
        for allowed in [vec![known(&made)], Vec::new()] {
            let (used, steps) = world.ask(&using(allowed), &[(WHICH, Reply::Row(0))]);
            assert!(is_right(&made, &used.unwrap()));
            assert!(steps.iter().any(|step| step.code.is_some()));
        }
    }
}

#[test]
fn the_maker_is_only_told_if_the_person_agrees() {
    for (row, has_maker) in [(0, true), (1, false)] {
        let world = World::new();
        let create = Create {
            attestation: Attestation::Direct,
            ..create("ann")
        };
        let made = world.make(
            create,
            &[(WHERE, Reply::Row(PHONE)), ("maker", Reply::Row(row))],
        );
        let AnswerKind::Created { attestation, .. } = &made.kind else {
            panic!()
        };
        let attestation = Value::read(attestation).unwrap();
        let format = attestation.get("fmt").unwrap().text();
        assert_eq!(format, Some(if has_maker { "packed" } else { "none" }));
    }
}

#[test]
fn going_back_and_away() {
    let world = World {
        keys: 0,
        ..World::new()
    };
    let request = using(Vec::new());
    let asking = Asking::new(&request, Box::new(world.clone()), Box::new(|| {}));
    thread::scope(|scope| {
        let answer = scope.spawn(|| asking.ask(&request, "https://example.com"));
        let (mut known, mut texts) = (0, Vec::new());
        while !answer.is_finished() {
            thread::sleep(Duration::from_millis(1));
            let Some((number, step)) = asking.step(known) else {
                continue;
            };
            known = number;
            texts.push(step.text.clone());
            match &*step.text {
                "Plug in your security key." => {
                    assert!(step.can_go_back);
                    asking.answer(number, Reply::Back);
                }
                _ if texts.len() == 1 => asking.answer(number, Reply::Row(1)),
                _ => asking.cancel(),
            }
        }
        assert_eq!(answer.join().unwrap().unwrap_err(), Refusal::NotAllowed);
        assert_eq!(
            texts,
            [
                "Where is your passkey?",
                "Plug in your security key.",
                "Where is your passkey?"
            ]
        );
    });
}
