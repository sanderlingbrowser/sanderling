/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what pages and the constellation say to each other about
//! <https://w3c.github.io/web-locks/>.

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericCallback;
use uuid::Uuid;

/// A page or a worker that asks for locks.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct WebLockClient(pub Uuid);

/// The number that a client gives to a request, and to the lock that it gets.
pub type WebLockNumber = u64;

#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum WebLockMode {
    Shared,
    Exclusive,
}

/// What to do when the lock is not free.
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum WhenTaken {
    Wait,
    GiveUp,
    Steal,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WebLocksMessage {
    /// Has to come before the others of this client.
    NewClient(GenericCallback<WebLocksAnswer>),
    Request {
        number: WebLockNumber,
        name: String,
        mode: WebLockMode,
        when_taken: WhenTaken,
    },
    /// Gives a lock back, or takes a request back.
    Release(WebLockNumber),
    /// Asks for all locks and requests of the origin.
    Query(WebLockNumber),
    /// Gives everything back.
    RemoveClient,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WebLocksAnswer {
    Granted(WebLockNumber),
    /// The lock is not free, and the request did not want to wait.
    Taken(WebLockNumber),
    /// The origin has too many locks and requests.
    Refused(WebLockNumber),
    /// Another request has stolen the lock.
    Stolen(WebLockNumber),
    Snapshot {
        number: WebLockNumber,
        held: Vec<WebLockInfo>,
        pending: Vec<WebLockInfo>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WebLockInfo {
    pub name: String,
    pub mode: WebLockMode,
    pub client: WebLockClient,
}
