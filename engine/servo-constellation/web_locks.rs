/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the locks that the pages and workers of an origin share.
//!
//! <https://w3c.github.io/web-locks/>

use std::collections::{HashMap, VecDeque};

use rustc_hash::FxHashMap;
use servo_base::generic_channel::GenericCallback;
use servo_base::id::PipelineId;
use servo_constellation_traits::web_locks::{
    WebLockClient, WebLockInfo, WebLockMode, WebLockNumber, WebLocksAnswer, WebLocksMessage,
    WhenTaken,
};
use servo_url::ImmutableOrigin;

/// How many locks and requests an origin can have at a time, and how many bytes their names can
/// take. They are kept in the process of the browser, which no page may fill.
const MOST_ENTRIES: usize = 10_000;
const MOST_NAME_BYTES: usize = 4 << 20;
/// How many pages and workers of an origin can use locks at a time.
const MOST_CLIENTS: usize = 5_000;

struct Client {
    /// The page, or the page that the worker belongs to.
    pipeline: PipelineId,
    origin: ImmutableOrigin,
    callback: GenericCallback<WebLocksAnswer>,
}

/// A lock or a request for one.
struct Entry {
    client: WebLockClient,
    number: WebLockNumber,
    mode: WebLockMode,
}

/// The locks of one name.
#[derive(Default)]
struct Lock {
    held: Vec<Entry>,
    waiting: VecDeque<Entry>,
}

impl Lock {
    /// Whether what is held leaves room for another one.
    fn has_room(&self, mode: WebLockMode) -> bool {
        match mode {
            WebLockMode::Exclusive => self.held.is_empty(),
            WebLockMode::Shared => {
                (self.held.iter()).all(|entry| entry.mode == WebLockMode::Shared)
            },
        }
    }
}

/// The locks of an origin, by their names.
#[derive(Default)]
struct Locks {
    by_name: HashMap<String, Lock>,
    /// How many are held or waited for.
    entries: usize,
    /// The length of all names, counted once for each entry, as an answer to a query has them.
    name_bytes: usize,
}

#[derive(Default)]
pub(crate) struct WebLocks {
    clients: FxHashMap<WebLockClient, Client>,
    locks: HashMap<ImmutableOrigin, Locks>,
}

impl WebLocks {
    pub(crate) fn handle(
        &mut self,
        source: PipelineId,
        origin: ImmutableOrigin,
        id: WebLockClient,
        message: WebLocksMessage,
    ) {
        if let WebLocksMessage::NewClient(callback) = message {
            // Requests of a client that is not here are not answered.
            let count = (self.clients.values()).filter(|client| client.origin == origin);
            if count.count() >= MOST_CLIENTS {
                return;
            }
            self.clients.entry(id).or_insert(Client {
                pipeline: source,
                origin,
                callback,
            });
            return;
        }
        // A process speaks only for its own clients.
        let is_own = self.clients.get(&id).is_some_and(|client| {
            client.pipeline.namespace_id == source.namespace_id && client.origin == origin
        });
        if !is_own {
            return;
        }
        match message {
            WebLocksMessage::NewClient(_) => {},
            WebLocksMessage::Request {
                number,
                name,
                mode,
                when_taken,
            } => self.request(origin, id, number, name, mode, when_taken),
            WebLocksMessage::Release(number) => {
                self.remove(&origin, |entry| entry.client == id && entry.number == number)
            },
            WebLocksMessage::Query(number) => self.answer_query(&origin, id, number),
            WebLocksMessage::RemoveClient => self.remove_clients(|client, _| *client == id),
        }
    }

    /// Gives back what a page and its workers have.
    pub(crate) fn remove_page(&mut self, pipeline: PipelineId) {
        self.remove_clients(|_, client| client.pipeline == pipeline);
    }

    fn request(
        &mut self,
        origin: ImmutableOrigin,
        client: WebLockClient,
        number: WebLockNumber,
        name: String,
        mode: WebLockMode,
        when_taken: WhenTaken,
    ) {
        let locks = self.locks.entry(origin).or_default();
        let name_bytes = locks.name_bytes.saturating_add(name.len());
        if locks.entries >= MOST_ENTRIES || name_bytes > MOST_NAME_BYTES {
            return tell(&self.clients, client, WebLocksAnswer::Refused(number));
        }
        let name_length = name.len();
        let lock = locks.by_name.entry(name).or_default();
        let count = lock.held.len() + lock.waiting.len();
        let entry = Entry {
            client,
            number,
            mode,
        };
        match when_taken {
            WhenTaken::Steal => {
                for stolen in lock.held.drain(..) {
                    tell(
                        &self.clients,
                        stolen.client,
                        WebLocksAnswer::Stolen(stolen.number),
                    );
                }
                lock.waiting.push_front(entry);
            },
            WhenTaken::GiveUp if !lock.waiting.is_empty() || !lock.has_room(mode) => {
                tell(&self.clients, client, WebLocksAnswer::Taken(number));
            },
            WhenTaken::GiveUp | WhenTaken::Wait => lock.waiting.push_back(entry),
        }
        // Less than before if it has stolen the lock from others.
        let new_count = lock.held.len() + lock.waiting.len();
        locks.entries = locks.entries + new_count - count;
        locks.name_bytes = locks.name_bytes + new_count * name_length - count * name_length;
        grant(&self.clients, lock);
    }

    fn remove(&mut self, origin: &ImmutableOrigin, is_gone: impl Fn(&Entry) -> bool) {
        let Some(locks) = self.locks.get_mut(origin) else {
            return;
        };
        let (mut entries, mut name_bytes) = (locks.entries, locks.name_bytes);
        locks.by_name.retain(|name, lock| {
            let count = lock.held.len() + lock.waiting.len();
            lock.held.retain(|entry| !is_gone(entry));
            lock.waiting.retain(|entry| !is_gone(entry));
            let gone = count - lock.held.len() - lock.waiting.len();
            if gone > 0 {
                entries -= gone;
                name_bytes -= gone * name.len();
                grant(&self.clients, lock);
            }
            !lock.held.is_empty() || !lock.waiting.is_empty()
        });
        (locks.entries, locks.name_bytes) = (entries, name_bytes);
        if locks.by_name.is_empty() {
            self.locks.remove(origin);
        }
    }

    fn remove_clients(&mut self, is_gone: impl Fn(&WebLockClient, &Client) -> bool) {
        let mut gone = Vec::new();
        self.clients.retain(|id, client| {
            let is_gone = is_gone(id, client);
            if is_gone {
                gone.push((*id, client.origin.clone()));
            }
            !is_gone
        });
        for (id, origin) in gone {
            self.remove(&origin, |entry| entry.client == id);
        }
    }

    fn answer_query(&self, origin: &ImmutableOrigin, client: WebLockClient, number: WebLockNumber) {
        let mut held = Vec::new();
        let mut pending = Vec::new();
        for (name, lock) in self.locks.get(origin).into_iter().flat_map(|locks| &locks.by_name) {
            let info = |entry: &Entry| WebLockInfo {
                name: name.clone(),
                mode: entry.mode,
                client: entry.client,
            };
            held.extend(lock.held.iter().map(info));
            pending.extend(lock.waiting.iter().map(info));
        }
        tell(
            &self.clients,
            client,
            WebLocksAnswer::Snapshot {
                number,
                held,
                pending,
            },
        );
    }
}

/// Hands the lock to those who wait, in their order.
fn grant(clients: &FxHashMap<WebLockClient, Client>, lock: &mut Lock) {
    while let Some(next) = lock.waiting.front() &&
        lock.has_room(next.mode)
    {
        let Some(entry) = lock.waiting.pop_front() else {
            return;
        };
        // If the client can't be told, its page ends soon, and that gives the lock back.
        tell(clients, entry.client, WebLocksAnswer::Granted(entry.number));
        lock.held.push(entry);
    }
}

fn tell(
    clients: &FxHashMap<WebLockClient, Client>,
    client: WebLockClient,
    answer: WebLocksAnswer,
) {
    if let Some(client) = clients.get(&client) {
        let _ = client.callback.send(answer);
    }
}
