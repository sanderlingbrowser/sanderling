//! Pictures for a painter in another process.
//!
//! The process that draws has the [`Chain`](crate::Chain). The painter's process has a
//! [`Front`](crate::Front) that follows it: each finished picture is sent there, the memory only
//! the first time. A picture is the painter's until it says that it has let go of it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use crate::chain::{Copied, Look};
use crate::system::Identity;
pub use crate::system::Passport;

/// A finished picture on its way to the painter.
pub struct Sent {
    pub picture: u64,
    pub size: [u32; 2],
    pub look: Look,
    pub memory: Memory,
    /// All pictures that the chain still has.
    pub alive: Vec<u64>,
}

pub enum Memory {
    /// The painter has got it before.
    Known,
    Shared(Passport),
    Copied(Copied),
}

/// What the painter says about the pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// It can be drawn into again.
    LetGo(u64),
    /// The painter cannot open shared memory.
    UseCopies,
}

/// The other process, for the painter.
pub struct Elsewhere {
    copies: AtomicBool,
    identity: OnceLock<Identity>,
    tell: Box<dyn Fn(Reply) + Send + Sync>,
}

impl Elsewhere {
    pub fn new(tell: impl Fn(Reply) + Send + Sync + 'static) -> Self {
        Self {
            copies: AtomicBool::new(false),
            identity: OnceLock::new(),
            tell: Box::new(tell),
        }
    }

    pub fn tell(&self, reply: Reply) {
        (self.tell)(reply);
    }

    /// Before there is a picture nobody knows, and then it makes no difference.
    pub fn copies(&self) -> bool {
        self.copies.load(Ordering::Acquire) || self.identity.get().is_none()
    }

    pub fn use_copies(&self) {
        if !self.copies.swap(true, Ordering::AcqRel) {
            self.tell(Reply::UseCopies);
        }
    }

    pub fn identity(&self) -> Option<Identity> {
        self.identity.get().copied()
    }

    pub fn set_identity(&self, identity: Identity) {
        let _ = self.identity.set(identity);
    }
}
