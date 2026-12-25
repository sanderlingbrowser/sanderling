//! `navigator.locks` between the pages of one extension, for which the browser grants the locks.
//! They end with their page.

use serde::Deserialize;
use serde_json::{Value, json};
use servo::{StringRequest, WebViewId, WorldDocumentId};

use super::session::document_id;

/// What a script wants. `id` is the script's own number for it.
#[derive(Deserialize)]
pub struct Wish {
    id: u64,
    name: String,
    shared: bool,
    /// Whether to give up instead of waiting.
    if_available: bool,
    /// Whether to take it from others, who are not asked.
    steal: bool,
}

/// `R` answers the script, with whether it has the lock.
pub struct Locks<R = StringRequest> {
    held: Vec<Lock>,
    /// The oldest first.
    waiting: Vec<(Lock, R)>,
}

struct Lock {
    webview: WebViewId,
    document: WorldDocumentId,
    id: u64,
    name: String,
    shared: bool,
}

pub trait Reply {
    fn granted(self, is_granted: bool);
}

impl Reply for StringRequest {
    fn granted(self, is_granted: bool) {
        self.success(is_granted.to_string());
    }
}

impl<R> Default for Locks<R> {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            waiting: Vec::new(),
        }
    }
}

impl<R: Reply> Locks<R> {
    pub fn ask(&mut self, webview: WebViewId, document: WorldDocumentId, wish: Wish, reply: R) {
        let lock = Lock {
            webview,
            document,
            id: wish.id,
            name: wish.name,
            shared: wish.shared,
        };
        if wish.steal {
            self.held.retain(|held| held.name != lock.name);
            self.held.push(lock);
            return reply.granted(true);
        }
        if wish.if_available {
            let is_free = self.is_free(&lock, self.waiting.len());
            if is_free {
                self.held.push(lock);
            }
            return reply.granted(is_free);
        }
        self.waiting.push((lock, reply));
        self.grant();
    }

    /// The script is done with a lock, or does not want it any more.
    pub fn release(&mut self, document: WorldDocumentId, id: u64) {
        self.end(|lock| lock.document == document && lock.id == id);
    }

    pub fn document_closed(&mut self, document: WorldDocumentId) {
        self.end(|lock| lock.document == document);
    }

    pub fn webview_closed(&mut self, webview: WebViewId) {
        self.end(|lock| lock.webview == webview);
    }

    fn end(&mut self, is_over: impl Fn(&Lock) -> bool) {
        self.held.retain(|lock| !is_over(lock));
        for (_, reply) in self.waiting.extract_if(.., |(lock, _)| is_over(lock)) {
            reply.granted(false);
        }
        self.grant();
    }

    /// Whether nothing speaks against a lock: neither who has it, nor the first `before` that wait.
    fn is_free(&self, lock: &Lock, before: usize) -> bool {
        let waiting = self.waiting[..before].iter().map(|(lock, _)| lock);
        self.held
            .iter()
            .chain(waiting)
            .all(|other| other.name != lock.name || (other.shared && lock.shared))
    }

    fn grant(&mut self) {
        let mut index = 0;
        while index < self.waiting.len() {
            if self.is_free(&self.waiting[index].0, index) {
                let (lock, reply) = self.waiting.remove(index);
                self.held.push(lock);
                reply.granted(true);
            } else {
                index += 1;
            }
        }
    }

    /// `LockManagerSnapshot`.
    pub fn describe(&self) -> Value {
        let describe = |lock: &Lock| {
            json!({
                "name": lock.name,
                "mode": if lock.shared { "shared" } else { "exclusive" },
                "clientId": document_id(lock.document),
            })
        };
        json!({
            "held": self.held.iter().map(describe).collect::<Vec<_>>(),
            "pending": self.waiting.iter().map(|(lock, _)| describe(lock)).collect::<Vec<_>>(),
        })
    }
}
