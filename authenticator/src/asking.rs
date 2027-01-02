//! How the browser asks.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sanderling_passkeys::{Answer, Refusal, Request};

use crate::flow;
use crate::hid::Wire;
#[cfg(target_os = "linux")]
use crate::linux as system;
#[cfg(target_os = "macos")]
use crate::macos as system;
use crate::own::Store;
use crate::person::Person;
use crate::phone::{NoRadio, Radio, Tunnel};
use crate::step::{Reply, Step};

/// Sites often give only a minute, which is short for finding a phone.
const SHORTEST_TIME: Duration = Duration::from_secs(180);

/// A key that is plugged in, or why it cannot be used.
pub enum Plugged {
    Key(Box<dyn Wire>),
    /// The system does not let the browser use it.
    Forbidden,
    /// The browser is in a Flatpak that sees no devices.
    Shut,
}

/// Whether the person has shown the system who they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verified {
    Yes,
    No,
    /// The system cannot tell, so there has to be a PIN.
    Unable,
}

/// What is outside of this: the devices, the network and the disk. Tests play all of it.
pub trait Outside: Send + Sync {
    /// Connects to a server for phones, at an address that begins with `wss:`.
    fn tunnel(&self, address: &str) -> Option<Box<dyn Tunnel>>;

    /// Where passkeys are kept. None if none are to be kept here, such as in private windows.
    fn file(&self) -> Option<PathBuf>;

    fn keys(&self) -> Vec<Plugged> {
        system::keys()
    }

    fn radio(&self) -> Result<Box<dyn Radio>, NoRadio> {
        system::radio()
    }

    /// Has the system ask for a finger or the password. `reason` completes "Sanderling wants to".
    /// `is_cancelled` is asked again and again.
    fn verify(&self, reason: &str, is_cancelled: &dyn Fn() -> bool) -> Verified {
        system::verify(reason, is_cancelled)
    }
}

/// Whether passkeys can be kept on this computer.
pub fn keeps_passkeys(file: &Path) -> bool {
    Store::open(file).is_some()
}

/// A question to the person.
pub struct Asking {
    person: Person,
    outside: Box<dyn Outside>,
}

impl Asking {
    /// Calls `wake` each time there is a new step.
    pub fn new(
        request: &Request,
        outside: Box<dyn Outside>,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let time = Duration::from_millis(request.timeout.into()).max(SHORTEST_TIME);
        Self {
            person: Person::new(Instant::now() + time, wake),
            outside,
        }
    }

    /// Waits for the answer, so it needs a thread of its own. The caller has checked that the page
    /// at `origin` belongs to the site.
    pub fn ask(&self, request: &Request, origin: &str) -> Result<Answer, Refusal> {
        flow::run(&self.person, &*self.outside, request, origin)
    }

    /// What to show now with its number, if it is not the one with the number `known`.
    pub fn step(&self, known: u64) -> Option<(u64, Step)> {
        self.person.step(known)
    }

    /// What the person says to the step with this number.
    pub fn answer(&self, number: u64, reply: Reply) {
        self.person.answer(number, reply);
    }

    /// Takes the question away again.
    pub fn cancel(&self) {
        self.person.cancel();
    }
}
