//! What the person sees and says while a page waits for a passkey. The flow runs on a thread of its
//! own and waits here, and the window shows the newest [`Step`].

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::ctap::Trouble;
use crate::hid::Watcher;
use crate::step::{Reply, Step};

#[derive(Default)]
struct State {
    step: Step,
    /// Goes up with each step, so that a reply to an older one does not count for the next.
    number: u64,
    reply: Option<Reply>,
    is_cancelled: bool,
}

pub struct Person {
    state: Mutex<State>,
    changed: Condvar,
    wake: Box<dyn Fn() + Send + Sync>,
    until: Instant,
}

impl Person {
    pub fn new(until: Instant, wake: Box<dyn Fn() + Send + Sync>) -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
            wake,
            until,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // For the window

    /// The step and its number, if it is another one than `known`.
    pub fn step(&self, known: u64) -> Option<(u64, Step)> {
        let state = self.state();
        (state.number != known).then(|| (state.number, state.step.clone()))
    }

    pub fn answer(&self, number: u64, reply: Reply) {
        let mut state = self.state();
        if state.number == number && state.reply.is_none() {
            state.reply = Some(reply);
            self.changed.notify_all();
        }
    }

    pub fn cancel(&self) {
        self.state().is_cancelled = true;
        self.changed.notify_all();
    }

    // For the flow

    pub fn show(&self, step: Step) {
        let mut state = self.state();
        if state.step == step && state.reply.is_none() && state.number > 0 {
            return;
        }
        state.step = step;
        state.number += 1;
        state.reply = None;
        drop(state);
        (self.wake)();
    }

    pub fn ask(&self, step: Step) -> Result<Reply, Trouble> {
        self.show(step);
        let mut state = self.state();
        loop {
            self.check_state(&state)?;
            if let Some(reply) = state.reply.take() {
                return Ok(reply);
            }
            let patience = self.until.saturating_duration_since(Instant::now());
            let waited = self.changed.wait_timeout(state, patience);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn check_state(&self, state: &State) -> Result<(), Trouble> {
        if state.is_cancelled {
            Err(Trouble::Cancelled)
        } else if state.reply == Some(Reply::Back) {
            Err(Trouble::Back)
        } else if Instant::now() >= self.until {
            Err(Trouble::TooLate)
        } else {
            Ok(())
        }
    }

    /// Waits a little, but not if the person has something to say.
    pub fn pause(&self, time: Duration) -> Result<(), Trouble> {
        let state = self.state();
        self.check_state(&state)?;
        let waited = self.changed.wait_timeout(state, time);
        self.check_state(&waited.unwrap_or_else(PoisonError::into_inner).0)
    }
}

impl Watcher for Person {
    fn check(&self) -> Result<(), Trouble> {
        self.check_state(&self.state())
    }

    fn needs_touch(&self) {
        let step = self.state().step.clone();
        self.show(Step {
            title: step.title,
            text: "Touch your security key.".into(),
            can_go_back: step.can_go_back,
            ..Step::default()
        });
    }
}
