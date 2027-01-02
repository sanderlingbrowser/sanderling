//! Just as much D-Bus as the portal takes, as the libraries for it are large. That of vault/ does
//! the same for the keyring. This one also understands values of any kind, and takes files.

use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// Nothing that is asked for here has a long answer.
const LONGEST: usize = 1 << 20;
/// How deep values may lie in each other.
const DEEPEST: u32 = 16;

const CALL: u8 = 1;
const ANSWER: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

pub struct Bus {
    stream: UnixStream,
    serial: u32,
    /// How others see us.
    pub name: String,
    /// Signals that came while something else was awaited.
    signals: Vec<Message>,
    files: Vec<OwnedFd>,
}

/// Where a call goes.
pub struct Place<'a> {
    pub to: &'a str,
    pub path: &'a str,
    pub interface: &'a str,
}

const BUS: Place = Place {
    to: "org.freedesktop.DBus",
    path: "/org/freedesktop/DBus",
    interface: "org.freedesktop.DBus",
};

impl Bus {
    pub fn connect() -> io::Result<Self> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let address = match address.filter(|address| !address.is_empty()) {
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
            name: String::new(),
            signals: Vec::new(),
            files: Vec::new(),
        };
        bus.sign_in()?;
        bus.name = bus
            .call(&BUS, "Hello", "", Body::default())?
            .reader()
            .text()?;
        Ok(bus)
    }

    /// Another handle, whose `shutdown` ends whatever waits here.
    pub fn stream(&self) -> io::Result<UnixStream> {
        self.stream.try_clone()
    }

    fn sign_in(&mut self) -> io::Result<()> {
        // SAFETY: it only returns a number.
        let user = unsafe { libc::geteuid() }.to_string();
        let user: String = user.bytes().map(|byte| format!("{byte:02x}")).collect();
        let patience = Duration::from_secs(5);
        self.stream.set_write_timeout(Some(patience))?;
        write!(self.stream, "\0AUTH EXTERNAL {user}\r\n")?;
        let until = Instant::now() + patience;
        self.expect("OK ", until)?;
        self.stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
        self.expect("AGREE_UNIX_FD", until)?;
        self.stream.write_all(b"BEGIN\r\n")
    }

    fn expect(&mut self, start: &str, until: Instant) -> io::Result<()> {
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") {
            let mut byte = [0];
            self.fill(&mut byte, Some(until))?;
            line.push(byte[0]);
            if line.len() > 1000 {
                return Err(wrong());
            }
        }
        if !line.starts_with(start.as_bytes()) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    /// Lets signals from an object come.
    pub fn listen(&mut self, path: &str) -> io::Result<()> {
        let mut body = Body::default();
        body.text(&format!("type='signal',path='{path}'"));
        self.call(&BUS, "AddMatch", "s", body).map(drop)
    }

    pub fn call(
        &mut self,
        place: &Place,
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
                (1, "o", place.path),
                (2, "s", place.interface),
                (3, "s", method),
                (6, "s", place.to),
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
        // What is only asked for has been answered by then. Whatever a person has to do comes
        // as a signal.
        let until = Instant::now() + Duration::from_secs(25);
        let answer = self.wait(Some(until), |message| {
            matches!(message.kind, ANSWER | ERROR) && message.answers == Some(serial)
        })?;
        if answer.kind == ERROR {
            return Err(io::Error::other(answer.error));
        }
        Ok(answer)
    }

    pub fn signal(
        &mut self,
        path: &str,
        member: &str,
        until: Option<Instant>,
    ) -> io::Result<Message> {
        self.wait(until, |message| {
            message.kind == SIGNAL && message.path == path && message.member == member
        })
    }

    /// Takes the only file that came with an answer.
    pub fn file(&mut self) -> Option<OwnedFd> {
        self.files.drain(..).next_back()
    }

    fn wait(
        &mut self,
        until: Option<Instant>,
        is_it: impl Fn(&Message) -> bool,
    ) -> io::Result<Message> {
        if let Some(place) = self.signals.iter().position(&is_it) {
            return Ok(self.signals.remove(place));
        }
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

    fn fill(&mut self, mut to: &mut [u8], until: Option<Instant>) -> io::Result<()> {
        while !to.is_empty() {
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(left)?;
            match self.receive(to) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => to = &mut to[count..],
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Reads, and keeps files that come along.
    fn receive(&mut self, to: &mut [u8]) -> io::Result<usize> {
        // Room for a head and more files than are ever sent, at the right multiple.
        let mut room = [0u64; 32];
        let mut part = libc::iovec {
            iov_base: to.as_mut_ptr().cast(),
            iov_len: to.len(),
        };
        // SAFETY: the structure points to the room above, and says how much there is. The files
        // that the system puts there are new and belong to nobody else.
        unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut part;
            message.msg_iovlen = 1;
            message.msg_control = room.as_mut_ptr().cast();
            message.msg_controllen = size_of_val(&room) as _;
            let file = self.stream.as_raw_fd();
            let count = libc::recvmsg(file, &mut message, libc::MSG_CMSG_CLOEXEC);
            let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
            let mut head = libc::CMSG_FIRSTHDR(&message);
            while let Some(about) = head.as_ref() {
                if about.cmsg_level == libc::SOL_SOCKET && about.cmsg_type == libc::SCM_RIGHTS {
                    let length = about.cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                    let files = libc::CMSG_DATA(head).cast::<i32>();
                    for at in 0..length / size_of::<i32>() {
                        let file = files.add(at).read_unaligned();
                        self.files.push(OwnedFd::from_raw_fd(file));
                    }
                }
                head = libc::CMSG_NXTHDR(&message, head);
            }
            self.files.truncate(16);
            Ok(count)
        }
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

#[derive(Default)]
pub struct Message {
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
            body: body.to_vec(),
            ..Self::default()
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
                (5, "u") => message.answers = Some(reader.number()?),
                (_, signature) => {
                    reader.skip(signature, 0)?;
                }
            }
        }
        Ok(message)
    }

    pub fn reader(&self) -> Reader<'_> {
        Reader {
            bytes: &self.body,
            place: 0,
        }
    }
}

/// Takes values out of a message. Each starts at a multiple of its size.
pub struct Reader<'a> {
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

    pub fn align(&mut self, to: usize) -> io::Result<()> {
        self.take(self.place.next_multiple_of(to) - self.place)?;
        Ok(())
    }

    pub fn number(&mut self) -> io::Result<u32> {
        self.align(4)?;
        let bytes = self.take(4)?.try_into().map_err(|_| wrong())?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn text(&mut self) -> io::Result<String> {
        let length = self.number()?;
        let text = self.take(length as usize)?.to_vec();
        self.take(1)?;
        String::from_utf8(text).map_err(|_| wrong())
    }

    pub fn signature(&mut self) -> io::Result<String> {
        let length = self.take(1)?[0];
        let text = self.take(length.into())?.to_vec();
        self.take(1)?;
        String::from_utf8(text).map_err(|_| wrong())
    }

    /// Calls for each thing in an array, which has to take all of it. `align` is that of a thing.
    pub fn each(
        &mut self,
        align: usize,
        mut take: impl FnMut(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        let length = self.number()? as usize;
        self.align(align)?;
        let end = self.place.checked_add(length).ok_or_else(wrong)?;
        if end > self.bytes.len() {
            return Err(wrong());
        }
        while self.place < end {
            let before = self.place;
            take(self)?;
            if self.place == before {
                return Err(wrong());
            }
        }
        Ok(())
    }

    /// Calls with the name and the kind of each value in an `a{sv}`. Says whether it took it.
    pub fn values(
        &mut self,
        mut take: impl FnMut(&mut Self, &str, &str) -> io::Result<bool>,
    ) -> io::Result<()> {
        self.each(8, |reader| {
            reader.align(8)?;
            let name = reader.text()?;
            let kind = reader.signature()?;
            if !take(reader, &name, &kind)? {
                reader.skip(&kind, 0)?;
            }
            Ok(())
        })
    }

    /// Goes past the first value that a signature tells of. Returns the rest of the signature.
    fn skip<'s>(&mut self, signature: &'s str, depth: u32) -> io::Result<&'s str> {
        if depth > DEEPEST {
            return Err(wrong());
        }
        let kind = signature.chars().next().ok_or_else(wrong)?;
        let mut rest = signature.get(kind.len_utf8()..).ok_or_else(wrong)?;
        match kind {
            'y' => self.take(1).map(drop)?,
            'n' | 'q' => {
                self.align(2)?;
                self.take(2)?;
            }
            'b' | 'i' | 'u' | 'h' => self.number().map(drop)?,
            'x' | 't' | 'd' => {
                self.align(8)?;
                self.take(8)?;
            }
            's' | 'o' => self.text().map(drop)?,
            'g' => self.signature().map(drop)?,
            'v' => {
                let signature = self.signature()?;
                if !self.skip(&signature, depth + 1)?.is_empty() {
                    return Err(wrong());
                }
            }
            'a' => {
                let align = match rest.chars().next() {
                    Some('x' | 't' | 'd' | '(' | '{') => 8,
                    Some('n' | 'q') => 2,
                    Some('y' | 'g' | 'v') => 1,
                    _ => 4,
                };
                let of = rest;
                // Also finds where the signature goes on if there is nothing in it.
                rest = after(of).ok_or_else(wrong)?;
                self.each(align, |reader| reader.skip(of, depth + 1).map(drop))?;
            }
            '(' | '{' => {
                self.align(8)?;
                let end = if kind == '(' { ')' } else { '}' };
                while !rest.starts_with(end) {
                    rest = self.skip(rest, depth + 1)?;
                }
                rest = &rest[1..];
            }
            _ => return Err(wrong()),
        }
        Ok(rest)
    }
}

/// What follows the first whole kind in a signature.
fn after(signature: &str) -> Option<&str> {
    let mut open = 0;
    for (at, kind) in signature.char_indices() {
        match kind {
            'a' => continue,
            '(' | '{' => open += 1,
            ')' | '}' => open -= 1,
            _ => {}
        }
        if open <= 0 {
            return signature.get(at + kind.len_utf8()..);
        }
    }
    None
}

/// Puts values into a message.
#[derive(Default)]
pub struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    pub fn number(&mut self, number: u32) {
        self.align(4);
        self.0.extend(number.to_le_bytes());
    }

    pub fn text(&mut self, text: &str) {
        self.number(text.len() as u32);
        self.0.extend(text.as_bytes());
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

    /// An `a{sv}`.
    pub fn values(&mut self, values: &[(&str, Value)]) {
        self.array(8, |body| {
            for (name, value) in values {
                body.align(8);
                body.text(name);
                match value {
                    Value::Text(text) => {
                        body.signature("s");
                        body.text(text);
                    }
                    Value::Number(number) => {
                        body.signature("u");
                        body.number(*number);
                    }
                    Value::Bool(value) => {
                        body.signature("b");
                        body.number((*value).into());
                    }
                }
            }
        });
    }
}

pub enum Value<'a> {
    Text(&'a str),
    Number(u32),
    Bool(bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        let mut body = Body::default();
        body.values(&[
            ("a", Value::Text("text")),
            ("many", Value::Number(7)),
            ("yes", Value::Bool(true)),
        ]);
        body.text("end");
        let mut reader = Reader {
            bytes: &body.0,
            place: 0,
        };
        let mut found = Vec::new();
        reader
            .values(|reader, name, kind| {
                found.push(format!("{name} {kind}"));
                Ok(name == "many" && reader.number()? == 7)
            })
            .unwrap();
        assert_eq!(found, ["a s", "many u", "yes b"]);
        assert_eq!(reader.text().unwrap(), "end");
        assert_eq!(reader.place, body.0.len());
    }

    /// What the portal answers for a stream, with everything that is not wanted passed over.
    #[test]
    fn skipping() {
        let mut body = Body::default();
        body.signature("a(ua{sv})");
        body.array(8, |body| {
            body.align(8);
            body.number(42);
            body.values(&[("x", Value::Number(1))]);
        });
        body.signature("(ii)");
        body.align(8);
        body.number(1);
        body.number(2);
        body.signature("ad");
        body.array(8, |_| {});
        body.text("end");
        let mut reader = Reader {
            bytes: &body.0,
            place: 0,
        };
        for _ in 0..3 {
            assert_eq!(reader.skip("v", 0).unwrap(), "");
        }
        assert_eq!(reader.text().unwrap(), "end");
        assert_eq!(after("a{sv}u"), Some("u"));
        assert_eq!(after("aa(ii)"), Some(""));
        assert_eq!(after("a(i"), None);
    }

    #[test]
    fn nonsense() {
        for length in 0..60 {
            for byte in [0, 1, 7, b'a', b'v', b'(', 0xff] {
                let bytes = vec![byte; length];
                let _ = Message::new(ANSWER, &bytes, length);
                for signature in ["v", "a{sv}", "a(ua{sv})", "(((", "aaaaaa", "é"] {
                    let _ = Reader {
                        bytes: &bytes,
                        place: 0,
                    }
                    .skip(signature, 0);
                }
            }
        }
        let deep = "(".repeat(300);
        assert!(
            Reader {
                bytes: &[],
                place: 0
            }
            .skip(&deep, 0)
            .is_err()
        );
    }
}
