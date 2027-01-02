//! How messages get to a security key on USB: in pieces of 64 bytes (CTAPHID).

use std::io;
use std::time::{Duration, Instant};

use crate::crypto;
use crate::ctap::Trouble;
use crate::{ctap, u2f};

pub type Piece = [u8; 64];

/// A key that is plugged in.
pub trait Wire: Send {
    fn write(&mut self, piece: &Piece) -> io::Result<()>;
    /// None if nothing has come in this time.
    fn read(&mut self, patience: Duration) -> io::Result<Option<Piece>>;
}

const START: u8 = 0x80;
const INIT: u8 = 0x06;
const MESSAGE: u8 = 0x03;
const CBOR: u8 = 0x10;
const CANCEL: u8 = 0x11;
const ALIVE: u8 = 0x3B;
const ERROR: u8 = 0x3F;
const EVERYONE: [u8; 4] = [0xFF; 4];
const KNOWS_CBOR: u8 = 0x04;
const WAITS_FOR_PERSON: u8 = 2;
/// Another program uses the key.
const BUSY: u8 = 6;

const IN_FIRST: usize = 57;
const IN_NEXT: usize = 59;
/// As much as fits into 1 + 128 pieces.
const LONGEST: usize = IN_FIRST + 128 * IN_NEXT;

/// How often it looks whether the answer is still wanted.
const GLANCE: Duration = Duration::from_millis(50);
/// A key that works says something at least every tenth of a second.
const SILENCE: Duration = Duration::from_secs(3);
/// For what has been cancelled.
const GOODBYE: Duration = Duration::from_secs(1);
const WHILE_BUSY: Duration = Duration::from_millis(200);

/// What the browser wants to know while it waits for a key.
pub trait Watcher: Sync {
    /// Fails once nobody wants the answer any more.
    fn check(&self) -> Result<(), Trouble>;
    /// The key blinks.
    fn needs_touch(&self);
}

pub struct Key<'a> {
    wire: Box<dyn Wire>,
    channel: [u8; 4],
    /// False for one that is only for U2F.
    pub knows_cbor: bool,
    watcher: &'a dyn Watcher,
}

impl<'a> Key<'a> {
    pub fn open(wire: Box<dyn Wire>, watcher: &'a dyn Watcher) -> Result<Self, Trouble> {
        let mut key = Self {
            wire,
            channel: EVERYONE,
            knows_cbor: false,
            watcher,
        };
        let nonce: [u8; 8] = crypto::random();
        key.send(INIT, &nonce)?;
        let since = Instant::now();
        // Another program may be talking to it at the same time, and gets its answers here too.
        while since.elapsed() < SILENCE {
            let (command, answer) = key.receive()?;
            if command == INIT && answer.len() >= 17 && answer[..8] == nonce {
                key.channel.copy_from_slice(&answer[8..12]);
                key.knows_cbor = answer[16] & KNOWS_CBOR != 0;
                return Ok(key);
            }
        }
        Err(Trouble::Gone)
    }

    /// For looking after it in another way from now on.
    pub fn watched_by<'b>(self, watcher: &'b dyn Watcher) -> Key<'b> {
        Key {
            wire: self.wire,
            channel: self.channel,
            knows_cbor: self.knows_cbor,
            watcher,
        }
    }

    fn write(&mut self, piece: &Piece) -> Result<(), Trouble> {
        self.wire.write(piece).map_err(gone)
    }

    fn send(&mut self, command: u8, message: &[u8]) -> Result<(), Trouble> {
        if message.len() > LONGEST {
            return Err(Trouble::Strange);
        }
        let (first, rest) = message.split_at(message.len().min(IN_FIRST));
        let mut piece = [0; 64];
        piece[..4].copy_from_slice(&self.channel);
        piece[4] = START | command;
        piece[5..7].copy_from_slice(&(message.len() as u16).to_be_bytes());
        piece[7..7 + first.len()].copy_from_slice(first);
        self.write(&piece)?;
        for (number, part) in rest.chunks(IN_NEXT).enumerate() {
            let mut piece = [0; 64];
            piece[..4].copy_from_slice(&self.channel);
            piece[4] = number as u8;
            piece[5..5 + part.len()].copy_from_slice(part);
            self.write(&piece)?;
        }
        Ok(())
    }

    /// The next piece for us.
    fn piece(&mut self, until: Instant) -> Result<Option<Piece>, Trouble> {
        loop {
            let patience = until.saturating_duration_since(Instant::now());
            match self.wire.read(patience).map_err(gone)? {
                Some(piece) if piece[..4] == self.channel => return Ok(Some(piece)),
                Some(_) if Instant::now() < until => {}
                _ => return Ok(None),
            }
        }
    }

    /// A whole message. Once the answer is not wanted any more, it tells the key so, and waits
    /// until that has understood.
    fn receive(&mut self) -> Result<(u8, Vec<u8>), Trouble> {
        let mut ends = Instant::now() + SILENCE;
        let mut given_up = None;
        let first = loop {
            if given_up.is_none()
                && let Err(trouble) = self.watcher.check()
            {
                given_up = Some(trouble);
                ends = Instant::now() + GOODBYE;
                self.send(CANCEL, &[])?;
            }
            match self.piece(Instant::now() + GLANCE)? {
                Some(piece) if piece[4] == START | ALIVE => {
                    if given_up.is_none() {
                        ends = Instant::now() + SILENCE;
                        if piece[7] == WAITS_FOR_PERSON {
                            self.watcher.needs_touch();
                        }
                    }
                }
                Some(piece) if piece[4] & START != 0 => break piece,
                // The rest of something older.
                Some(_) => {}
                None => {}
            }
            if Instant::now() > ends {
                return Err(given_up.unwrap_or(Trouble::Gone));
            }
        };
        let length = usize::from(u16::from_be_bytes([first[5], first[6]]));
        if length > LONGEST {
            return Err(Trouble::Strange);
        }
        let mut message = first[7..].to_vec();
        let mut number = 0;
        while message.len() < length {
            let piece = self.piece(Instant::now() + SILENCE)?.ok_or(Trouble::Gone)?;
            if piece[4] != number {
                return Err(Trouble::Strange);
            }
            number += 1;
            message.extend(&piece[5..]);
        }
        message.truncate(length);
        match given_up {
            Some(trouble) => Err(trouble),
            None => Ok((first[4] & !START, message)),
        }
    }

    fn exchange(&mut self, command: u8, message: &[u8]) -> Result<Vec<u8>, Trouble> {
        loop {
            self.send(command, message)?;
            match self.receive()? {
                (answered, answer) if answered == command => return Ok(answer),
                (ERROR, error) if error.first() == Some(&BUSY) => {
                    self.watcher.check()?;
                    std::thread::sleep(WHILE_BUSY);
                }
                _ => return Err(Trouble::Strange),
            }
        }
    }
}

fn gone(error: io::Error) -> Trouble {
    log::info!("security key: {error}");
    Trouble::Gone
}

impl ctap::Channel for Key<'_> {
    fn say(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble> {
        let answer = self.exchange(CBOR, message)?;
        match answer.split_first() {
            Some((0, rest)) => Ok(rest.to_vec()),
            Some((status, _)) => Err(Trouble::Status(*status)),
            None => Err(Trouble::Strange),
        }
    }
}

impl u2f::Channel for Key<'_> {
    fn say(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble> {
        self.exchange(MESSAGE, message)
    }

    fn wait_for_touch(&mut self) -> Result<(), Trouble> {
        self.watcher.needs_touch();
        self.watcher.check()
    }
}
