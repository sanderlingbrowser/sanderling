//! Passes pictures of another process on to a painter in a third one.

use std::collections::HashSet;

use crate::chain::Front;
use crate::elsewhere::{Copied, Memory, Reply, Sent};
use crate::system::Passport;

/// Stands where the painter would be for a [`Front`], and sends what that has to another process.
pub struct Relay {
    front: Front,
    /// Which picture was sent last; 0 for none.
    serial: u64,
    /// The pictures whose memory the painter has.
    known: HashSet<u64>,
}

impl Relay {
    pub fn new(front: Front) -> Self {
        Self {
            front,
            serial: 0,
            known: HashSet::new(),
        }
    }

    /// The newest picture, unless it was sent before. It is the painter's until
    /// [`answer`](Self::answer) says that it has let go of it.
    pub fn next(&mut self) -> Option<Sent> {
        let shared = &self.front.0;
        let newest = shared.hold_newest(self.serial)?;
        self.serial = newest.serial;
        let picture = &*newest.picture;
        self.known.retain(|&picture| shared.has(picture));
        let memory = if self.known.contains(&picture.id) {
            Memory::Known
        } else {
            let passport = picture.export.as_ref().filter(|_| !shared.origin.copies());
            let passport =
                passport.and_then(|export| Passport::new(export, shared.origin.identity()?));
            match passport {
                Some(passport) => {
                    self.known.insert(picture.id);
                    Memory::Shared(passport)
                }
                None => {
                    let mut copied = None;
                    picture.read(&shared.origin, |bytes, pitch| {
                        let bytes = Box::new(bytes.to_vec());
                        copied = Some(Memory::Copied(Copied { bytes, pitch }));
                    });
                    // The painter has got a copy, and does not need the picture.
                    shared.let_go(picture.id);
                    copied?
                }
            }
        };
        Some(Sent {
            picture: picture.id,
            size: picture.size,
            look: picture.look,
            memory,
            alive: self.front.alive(),
        })
    }

    pub fn answer(&self, reply: Reply) {
        match reply {
            Reply::LetGo(picture) => self.front.0.let_go(picture),
            Reply::UseCopies => self.front.0.origin.use_copies(),
        }
    }
}

impl Drop for Relay {
    /// The painter does not show it any more, or is gone.
    fn drop(&mut self) {
        for &picture in &self.known {
            self.front.0.let_go(picture);
        }
    }
}
