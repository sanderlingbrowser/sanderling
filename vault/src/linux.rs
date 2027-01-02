//! A key in the keyring of the desktop, through the Secret Service: GNOME Keyring, KWallet,
//! KeePassXC and others. The user's password opens it when they sign in.
//!
//! This speaks just as much D-Bus as that takes, as the libraries for it are large.

use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::keys::{Found, Keys, Note};

const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
/// How the item with the key is found.
const ATTRIBUTES: [(&str, &str); 2] = [("application", "sanderling"), ("kind", "profile key")];
const LABEL: &str = "Sanderling (key for cookies, site data and history)";

/// Where KWallet says whether a wallet is open.
const WALLETS: [(&str, &str); 2] = [
    ("org.kde.kwalletd6", "/modules/kwalletd6"),
    ("org.kde.kwalletd5", "/modules/kwalletd5"),
];

/// The keyring may still have to be started. The browser's first page waits for this.
const PATIENCE: Duration = Duration::from_secs(4);
/// If files need the key. After signing in, everything is slow.
const LONG_PATIENCE: Duration = Duration::from_secs(15);
/// For typing a password.
/// The browser's window comes after it.
const FOR_PEOPLE: Duration = Duration::from_secs(120);
/// Nothing that is asked for here has a long answer.
const LONGEST: usize = 1 << 20;

pub struct System;

impl crate::keys::System for System {
    fn find(&self, note: &Note) -> Found {
        find(note).unwrap_or_else(|error| {
            log::info!("no keyring: {error}");
            // Whoever had a key is told that it is locked.
            Found::NoPlace
        })
    }

    fn make(&self, new: [u8; 32], _: &mut Note) -> Option<[u8; 32]> {
        match make(&new) {
            Ok(key) => key,
            Err(error) => {
                log::warn!("the keyring did not take the key: {error}");
                None
            }
        }
    }
}

fn find(note: &Note) -> io::Result<Found> {
    let has_files = !note.id.is_empty();
    let mut keyring = Keyring::open(if has_files { LONG_PATIENCE } else { PATIENCE })?;
    let (open, locked) = keyring.search()?;
    if let Some(key) = keyring.pick(&open, note)? {
        return Ok(Found::Key(key));
    }
    let collection = keyring.default_collection()?;
    // Some do not say what is in a locked one.
    let is_locked = match &collection {
        Some(collection) => keyring.is_locked(collection)?,
        None => false,
    };
    if locked.is_empty() && !is_locked {
        return Ok(collection.map_or(Found::NoPlace, |_| Found::None));
    }
    // Asking for a password at every start would be worse than files as they were before. Once some
    // are sealed, there is no other way.
    if !has_files && !keyring.is_open_wallet() {
        return Ok(Found::Locked);
    }
    let what = if locked.is_empty() {
        collection.into_iter().collect()
    } else {
        locked
    };
    if !keyring.unlock(&what, if has_files { FOR_PEOPLE } else { PATIENCE })? {
        return Ok(Found::Locked);
    }
    let (open, _) = keyring.search()?;
    Ok(keyring.pick(&open, note)?.map_or(Found::None, Found::Key))
}

fn make(new: &[u8; 32]) -> io::Result<Option<[u8; 32]>> {
    let mut keyring = Keyring::open(PATIENCE)?;
    let Some(collection) = keyring.default_collection()? else {
        return Ok(None);
    };
    let Some(item) = keyring.create(&collection, new)? else {
        return Ok(None);
    };
    // As it will be found the next time.
    let (open, _) = keyring.search()?;
    if !open.contains(&item) {
        return Ok(None);
    }
    Ok(keyring.secret(&item)?.filter(|key| key == new))
}

struct Keyring {
    bus: Bus,
    session: String,
}

impl Keyring {
    fn open(patience: Duration) -> io::Result<Self> {
        let mut bus = Bus::connect(patience)?;
        let mut body = Body::default();
        // The bus belongs to the user, as the keyring does once it is open. Encrypting on the way
        // would keep the key from nobody who could not ask for it too.
        body.text("plain");
        body.signature("s");
        body.text("");
        let answer = bus.call(
            ROOT,
            "org.freedesktop.Secret.Service",
            "OpenSession",
            "sv",
            body,
        )?;
        let mut answer = answer.reader();
        answer.variant()?;
        let session = answer.text()?;
        Ok(Self { bus, session })
    }

    fn service(&mut self, method: &str, signature: &str, body: Body) -> io::Result<Message> {
        self.bus.call(
            ROOT,
            "org.freedesktop.Secret.Service",
            method,
            signature,
            body,
        )
    }

    /// The keys that can be read, and those that are locked.
    fn search(&mut self) -> io::Result<(Vec<String>, Vec<String>)> {
        let mut body = Body::default();
        body.attributes();
        let answer = self.service("SearchItems", "a{ss}", body)?;
        let mut answer = answer.reader();
        Ok((answer.texts()?, answer.texts()?))
    }

    /// The key that files were sealed with, or else any.
    fn pick(&mut self, items: &[String], note: &Note) -> io::Result<Option<[u8; 32]>> {
        let mut first = None;
        for item in items {
            let Some(key) = self.secret(item)? else {
                continue;
            };
            if crate::keys::hex(&Keys::from(key).id) == note.id {
                return Ok(Some(key));
            }
            first.get_or_insert(key);
        }
        Ok(first)
    }

    fn secret(&mut self, item: &str) -> io::Result<Option<[u8; 32]>> {
        let mut body = Body::default();
        body.text(&self.session);
        let answer = self
            .bus
            .call(item, "org.freedesktop.Secret.Item", "GetSecret", "o", body)?;
        let mut answer = answer.reader();
        answer.align(8)?;
        answer.text()?;
        answer.bytes()?;
        Ok(answer.bytes()?.try_into().ok())
    }

    fn default_collection(&mut self) -> io::Result<Option<String>> {
        let mut body = Body::default();
        body.text("default");
        let answer = self.service("ReadAlias", "s", body)?;
        let path = answer.reader().text()?;
        Ok((path != "/").then_some(path))
    }

    fn is_locked(&mut self, collection: &str) -> io::Result<bool> {
        let mut body = Body::default();
        body.text("org.freedesktop.Secret.Collection");
        body.text("Locked");
        let properties = "org.freedesktop.DBus.Properties";
        let answer = self.bus.call(collection, properties, "Get", "ss", body)?;
        let mut answer = answer.reader();
        if answer.signature()? != "b" {
            return Err(wrong());
        }
        Ok(answer.number()? != 0)
    }

    /// KWallet 5 and early 6 call every wallet locked until a program has unlocked it through this service, also
    /// one that opened when the user signed in. For those, unlocking asks for no password.
    fn is_open_wallet(&mut self) -> bool {
        let Ok(owner) = self.bus.owner(SERVICE) else {
            return false;
        };
        // Newer ones have a program of its own for the service, which says it right.
        WALLETS.iter().any(|(name, path)| {
            // Calling a name that nobody has would start it.
            self.bus.owner(name).is_ok_and(|other| other == owner)
                && self.is_wallet_open(name, path).unwrap_or(false)
        })
    }

    fn is_wallet_open(&mut self, name: &str, path: &str) -> io::Result<bool> {
        let interface = "org.kde.KWallet";
        let bus = &mut self.bus;
        let answer = bus.call_to(name, path, interface, "networkWallet", "", Body::default())?;
        let mut body = Body::default();
        body.text(&answer.reader().text()?);
        let answer = bus.call_to(name, path, interface, "isOpen", "s", body)?;
        Ok(answer.reader().number()? != 0)
    }

    /// Asks the user if necessary, who has some time to answer. Returns whether it worked.
    fn unlock(&mut self, what: &[String], time: Duration) -> io::Result<bool> {
        let mut body = Body::default();
        body.array(4, |body| what.iter().for_each(|path| body.text(path)));
        let answer = self.service("Unlock", "ao", body)?;
        let mut answer = answer.reader();
        let unlocked = answer.texts()?;
        let prompt = answer.text()?;
        if prompt == "/" {
            return Ok(!unlocked.is_empty());
        }
        self.ask(&prompt, time)
    }

    /// Returns the new item, or None if the user has said no.
    fn create(&mut self, collection: &str, key: &[u8; 32]) -> io::Result<Option<String>> {
        let mut body = Body::default();
        body.array(8, |body| {
            body.align(8);
            body.text("org.freedesktop.Secret.Item.Label");
            body.signature("s");
            body.text(LABEL);
            body.align(8);
            body.text("org.freedesktop.Secret.Item.Attributes");
            body.signature("a{ss}");
            body.attributes();
        });
        body.align(8);
        body.text(&self.session);
        body.bytes(&[]);
        body.bytes(key);
        body.text("application/octet-stream");
        // Whether to replace one with the same attributes. That could belong to another profile.
        body.number(0);
        let interface = "org.freedesktop.Secret.Collection";
        let answer = self
            .bus
            .call(collection, interface, "CreateItem", "a{sv}(oayays)b", body)?;
        let mut answer = answer.reader();
        let item = answer.text()?;
        let prompt = answer.text()?;
        if item != "/" {
            return Ok(Some(item));
        }
        if prompt == "/" || !self.ask(&prompt, FOR_PEOPLE)? {
            return Ok(None);
        }
        let (open, _) = self.search()?;
        for item in open {
            if self.secret(&item)?.as_ref() == Some(key) {
                return Ok(Some(item));
            }
        }
        Ok(None)
    }

    /// Has the keyring show its window. Returns whether the user has agreed.
    fn ask(&mut self, prompt: &str, time: Duration) -> io::Result<bool> {
        let interface = "org.freedesktop.Secret.Prompt";
        let mut body = Body::default();
        body.text(&format!(
            "type='signal',interface='{interface}',member='Completed',path='{prompt}'"
        ));
        self.bus.call_bus("AddMatch", "s", body)?;
        let mut body = Body::default();
        body.text("");
        self.bus.call(prompt, interface, "Prompt", "s", body)?;
        let patience = std::mem::replace(&mut self.bus.patience, time);
        let signal = self.bus.wait(|message| {
            message.kind == SIGNAL && message.member == "Completed" && message.path == prompt
        });
        self.bus.patience = patience;
        let was_dismissed = signal?.reader().number()? != 0;
        Ok(!was_dismissed)
    }
}

const CALL: u8 = 1;
const ANSWER: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

struct Bus {
    stream: UnixStream,
    serial: u32,
    patience: Duration,
    /// Signals that came while something else was awaited. A prompt can end before it has answered.
    signals: Vec<Message>,
}

impl Bus {
    fn connect(patience: Duration) -> io::Result<Self> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let address = address.filter(|address| !address.is_empty());
        let address = match address {
            Some(address) => address,
            None => {
                let folder = std::env::var("XDG_RUNTIME_DIR").map_err(io::Error::other)?;
                format!("unix:path={folder}/bus")
            }
        };
        let mut result = Err(ErrorKind::Unsupported.into());
        for address in address.split(';') {
            result = connect_to(address);
            if result.is_ok() {
                break;
            }
        }
        let mut bus = Self {
            stream: result?,
            serial: 0,
            patience,
            signals: Vec::new(),
        };
        bus.sign_in()?;
        bus.call_bus("Hello", "", Body::default())?;
        Ok(bus)
    }

    fn sign_in(&mut self) -> io::Result<()> {
        // SAFETY: it only returns a number.
        let user = unsafe { libc::geteuid() }.to_string();
        let user = crate::keys::hex(user.as_bytes());
        self.stream.set_write_timeout(Some(self.patience))?;
        write!(self.stream, "\0AUTH EXTERNAL {user}\r\n")?;
        let until = Instant::now() + self.patience;
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") {
            let mut byte = [0];
            self.fill(&mut byte, until)?;
            line.push(byte[0]);
            if line.len() > 1000 {
                return Err(wrong());
            }
        }
        if !line.starts_with(b"OK ") {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.stream.write_all(b"BEGIN\r\n")
    }

    fn call_bus(&mut self, method: &str, signature: &str, body: Body) -> io::Result<Message> {
        let name = "org.freedesktop.DBus";
        self.call_to(name, "/org/freedesktop/DBus", name, method, signature, body)
    }

    /// Which program has a name.
    fn owner(&mut self, name: &str) -> io::Result<String> {
        let mut body = Body::default();
        body.text(name);
        self.call_bus("GetNameOwner", "s", body)?.reader().text()
    }

    fn call(
        &mut self,
        path: &str,
        interface: &str,
        method: &str,
        signature: &str,
        body: Body,
    ) -> io::Result<Message> {
        self.call_to(SERVICE, path, interface, method, signature, body)
    }

    fn call_to(
        &mut self,
        to: &str,
        path: &str,
        interface: &str,
        method: &str,
        signature: &str,
        body: Body,
    ) -> io::Result<Message> {
        self.serial += 1;
        let serial = self.serial;
        let mut message = Body(vec![b'l', CALL, 0, 1]);
        message.number(body.0.len() as u32);
        message.number(serial);
        message.array(8, |head| {
            for (field, kind, value) in [
                (1, "o", path),
                (2, "s", interface),
                (3, "s", method),
                (6, "s", to),
            ] {
                head.align(8);
                head.0.push(field);
                head.signature(kind);
                head.text(value);
            }
            if !signature.is_empty() {
                head.align(8);
                head.0.push(8);
                head.signature("g");
                head.signature(signature);
            }
        });
        message.align(8);
        message.0.extend(body.0);
        self.stream.write_all(&message.0)?;
        let answer = self.wait(|message| {
            matches!(message.kind, ANSWER | ERROR) && message.answers == Some(serial)
        })?;
        if answer.kind == ERROR {
            return Err(io::Error::other(answer.error));
        }
        Ok(answer)
    }

    fn wait(&mut self, is_it: impl Fn(&Message) -> bool) -> io::Result<Message> {
        if let Some(place) = self.signals.iter().position(&is_it) {
            return Ok(self.signals.remove(place));
        }
        let until = Instant::now() + self.patience;
        loop {
            let mut start = [0; 16];
            self.fill(&mut start, until)?;
            let number = |at: usize| {
                let bytes = [start[at], start[at + 1], start[at + 2], start[at + 3]];
                u32::from_le_bytes(bytes) as usize
            };
            let (body, fields) = (number(4), number(12));
            if start[0] != b'l' || body > LONGEST || fields > LONGEST {
                return Err(wrong());
            }
            let mut rest = vec![0; fields.next_multiple_of(8) + body];
            self.fill(&mut rest, until)?;
            let message = Message::new(start[1], &rest, fields)?;
            if is_it(&message) {
                return Ok(message);
            }
            if message.kind == SIGNAL && self.signals.len() < 100 {
                self.signals.push(message);
            }
        }
    }

    fn fill(&mut self, mut to: &mut [u8], until: Instant) -> io::Result<()> {
        while !to.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(Some(left))?;
            match self.stream.read(to) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => to = &mut to[count..],
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// An address such as `unix:path=/run/user/1000/bus,guid=…`.
fn connect_to(address: &str) -> io::Result<UnixStream> {
    let options = address
        .strip_prefix("unix:")
        .ok_or(ErrorKind::Unsupported)?;
    for option in options.split(',') {
        match option.split_once('=') {
            Some(("path", path)) => {
                use std::os::unix::ffi::OsStringExt;
                return UnixStream::connect(std::ffi::OsString::from_vec(unescape(path)));
            }
            Some(("abstract", name)) => {
                use std::os::linux::net::SocketAddrExt;
                let address = std::os::unix::net::SocketAddr::from_abstract_name(unescape(name))?;
                return UnixStream::connect_addr(&address);
            }
            _ => {}
        }
    }
    Err(ErrorKind::Unsupported.into())
}

fn unescape(text: &str) -> Vec<u8> {
    let mut bytes = text.bytes();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        let mut digit = || char::from(bytes.next()?).to_digit(16);
        result.push(match byte {
            b'%' => match (digit(), digit()) {
                (Some(high), Some(low)) => (high * 16 + low) as u8,
                _ => b'%',
            },
            byte => byte,
        });
    }
    result
}

fn wrong() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "the answer makes no sense")
}

struct Message {
    kind: u8,
    answers: Option<u32>,
    path: String,
    member: String,
    error: String,
    body: Vec<u8>,
}

impl Message {
    /// `rest` is what comes after the first 16 bytes, and starts with the fields.
    fn new(kind: u8, rest: &[u8], fields: usize) -> io::Result<Self> {
        let body = rest.get(fields.next_multiple_of(8)..).ok_or_else(wrong)?;
        let mut message = Self {
            kind,
            answers: None,
            path: String::new(),
            member: String::new(),
            error: String::new(),
            body: body.to_vec(),
        };
        // The fields start at a multiple of 8, so places can be counted from there.
        let mut reader = Reader {
            bytes: rest.get(..fields).ok_or_else(wrong)?,
            place: 0,
        };
        while reader.place < fields {
            reader.align(8)?;
            let field = reader.take(1)?[0];
            match (field, &*reader.signature()?) {
                (1, "o") => message.path = reader.text()?,
                (3, "s") => message.member = reader.text()?,
                (4, "s") => message.error = reader.text()?,
                (5 | 9, "u") => {
                    let number = reader.number()?;
                    if field == 5 {
                        message.answers = Some(number);
                    }
                }
                (_, "g") => {
                    reader.signature()?;
                }
                (_, "s" | "o") => {
                    reader.text()?;
                }
                _ => return Err(wrong()),
            }
        }
        Ok(message)
    }

    fn reader(&self) -> Reader<'_> {
        Reader {
            bytes: &self.body,
            place: 0,
        }
    }
}

/// Takes values out of a message. Each starts at a multiple of its size.
struct Reader<'a> {
    bytes: &'a [u8],
    place: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let end = self.place.checked_add(count).ok_or_else(wrong)?;
        let bytes = self.bytes.get(self.place..end).ok_or_else(wrong)?;
        self.place = end;
        Ok(bytes)
    }

    fn align(&mut self, to: usize) -> io::Result<()> {
        self.take(self.place.next_multiple_of(to) - self.place)?;
        Ok(())
    }

    fn number(&mut self) -> io::Result<u32> {
        self.align(4)?;
        let bytes = self.take(4)?.try_into().map_err(|_| wrong())?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let length = self.number()?;
        self.take(length as usize)
    }

    fn text(&mut self) -> io::Result<String> {
        let text = self.bytes()?.to_vec();
        self.take(1)?;
        String::from_utf8(text).map_err(|_| wrong())
    }

    fn signature(&mut self) -> io::Result<String> {
        let length = self.take(1)?[0];
        let text = self.take(length.into())?.to_vec();
        self.take(1)?;
        String::from_utf8(text).map_err(|_| wrong())
    }

    fn texts(&mut self) -> io::Result<Vec<String>> {
        let length = self.number()? as usize;
        let end = self.place + length;
        let mut texts = Vec::new();
        while self.place < end {
            texts.push(self.text()?);
        }
        Ok(texts)
    }

    /// Goes past what `OpenSession` answers: a text, or bytes.
    fn variant(&mut self) -> io::Result<()> {
        match &*self.signature()? {
            "s" => self.text().map(drop),
            "ay" => self.bytes().map(drop),
            _ => Err(wrong()),
        }
    }
}

/// Puts values into a message.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn number(&mut self, number: u32) {
        self.align(4);
        self.0.extend(number.to_le_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.number(bytes.len() as u32);
        self.0.extend(bytes);
    }

    fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, signature: &str) {
        self.0.push(signature.len() as u8);
        self.0.extend(signature.as_bytes());
        self.0.push(0);
    }

    /// `align` is that of what is in it.
    fn array(&mut self, align: usize, fill: impl FnOnce(&mut Self)) {
        self.number(0);
        let length = self.0.len() - 4;
        self.align(align);
        let start = self.0.len();
        fill(self);
        let count = (self.0.len() - start) as u32;
        self.0[length..length + 4].copy_from_slice(&count.to_le_bytes());
    }

    fn attributes(&mut self) {
        self.array(8, |body| {
            for (name, value) in ATTRIBUTES {
                body.align(8);
                body.text(name);
                body.text(value);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        let mut body = Body::default();
        body.signature("s");
        body.text("abc");
        body.array(8, |body| {
            body.align(8);
            body.text("x");
        });
        body.array(4, |body| {
            ["a", "", "bcd"].iter().for_each(|text| body.text(text))
        });
        body.bytes(&[1, 2, 3]);
        let mut reader = Reader {
            bytes: &body.0,
            place: 0,
        };
        reader.variant().unwrap();
        assert_eq!(reader.number().unwrap(), 6);
        reader.align(8).unwrap();
        assert_eq!(reader.text().unwrap(), "x");
        assert_eq!(reader.texts().unwrap(), ["a", "", "bcd"]);
        assert_eq!(reader.bytes().unwrap(), [1, 2, 3]);
        assert_eq!(reader.place, body.0.len());
        assert!(reader.number().is_err());
    }

    #[test]
    fn nonsense() {
        for length in 0..40 {
            for byte in [0, 1, 7, 0x73, 0xff] {
                let bytes = vec![byte; length];
                let _ = Message::new(ANSWER, &bytes, length);
                let mut reader = Reader {
                    bytes: &bytes,
                    place: 0,
                };
                let _ = reader.texts();
                let _ = reader.variant();
            }
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(unescape("/run/a%20b%2"), b"/run/a b%");
        assert!(connect_to("tcp:host=localhost").is_err());
    }
}
