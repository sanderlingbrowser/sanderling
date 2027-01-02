//! The timeouts of async waits for an embedder without timers of ours: one thread for the whole process, from the first of them on.

use alloc::collections::BTreeMap;
use core::time::Duration;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use super::wait_async::WaitKey;
use super::waiters::{Ticket, WaitResult};

/// By time, then by number.
type Due = BTreeMap<(Instant, u64), (Ticket, WaitKey)>;

#[derive(Default)]
struct Alarms {
    due: Mutex<(Due, u64)>,
    changed: Condvar,
}

impl Alarms {
    fn lock(&self) -> MutexGuard<'_, (Due, u64)> {
        self.due.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let mut due = self.lock();
        loop {
            let Some((&(at, _), _)) = due.0.first_key_value() else {
                due = self.changed.wait(due).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = at.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                due = self.changed.wait_timeout(due, left).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            let Some((_, (ticket, key))) = due.0.pop_first() else { continue };
            drop(due);
            // Unless a notify was first
            if ticket.take().is_some() {
                key.post(WaitResult::TimedOut);
                key.inbox.ring();
            }
            due = self.lock();
        }
    }
}

fn alarms() -> &'static Alarms {
    static ALARMS: OnceLock<&'static Alarms> = OnceLock::new();
    ALARMS.get_or_init(|| {
        let alarms: &'static Alarms = alloc::boxed::Box::leak(alloc::boxed::Box::default());
        std::thread::Builder::new().name("WaitAlarms".into()).spawn(|| alarms.run()).expect("a thread for timeouts");
        alarms
    })
}

/// Ends a wait when its time is over, unless it is dropped before.
pub(super) struct Alarm(Option<(Instant, u64)>);

impl Alarm {
    pub(super) fn set(delay: Duration, ticket: Ticket, key: WaitKey) -> Self {
        // A time that the clock cannot tell never comes.
        let Some(at) = Instant::now().checked_add(delay) else { return Self(None) };
        let alarms = alarms();
        let mut due = alarms.lock();
        due.1 += 1;
        let place = (at, due.1);
        due.0.insert(place, (ticket, key));
        if due.0.first_key_value().is_some_and(|(first, _)| *first == place) {
            alarms.changed.notify_one();
        }
        Self(Some(place))
    }
}

impl Drop for Alarm {
    fn drop(&mut self) {
        if let Some(place) = self.0 {
            alarms().lock().0.remove(&place);
        }
    }
}
