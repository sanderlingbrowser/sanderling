use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::time::Duration;

use j8lockfree::{PushList, Receiver, Sender};

use crate::{AsyncJob, ContextBrand, Error, ErrorKind, HostReaction, JsObject, ObjectKind, Property, Scope, ScopeGlobal, Settle, Value, ValueBrand};

use super::waiters::{Place, Ticket, WaitResult};
use super::{Backing, SharedMemory};

impl WaitResult {
    pub fn text(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotEqual => "not-equal",
            Self::TimedOut => "timed-out",
        }
    }
}

/// The async waits of one agent that others completed, not settled yet.
#[derive(Default)]
pub(super) struct Inbox(PushList<(u64, WaitResult)>);

impl Inbox {
    /// In the order they were posted.
    fn take(&self) -> Vec<(u64, WaitResult)> {
        let mut completed: Vec<_> = self.0.take().collect();
        completed.reverse();
        completed
    }
}

#[derive(Clone)]
pub(super) struct WaitKey {
    pub(super) inbox: Arc<Inbox>,
    pub(super) id: u64,
}

impl WaitKey {
    pub(super) fn is_of(&self, inbox: &Arc<Inbox>) -> bool {
        Arc::ptr_eq(&self.inbox, inbox)
    }

    pub(super) fn post(&self, result: WaitResult) {
        assert!(self.inbox.0.push((self.id, result)).is_ok(), "an inbox is never sealed");
    }
}

#[derive(Default)]
pub(super) struct Notification {
    pub(super) count: usize,
    pub(super) local: Vec<u64>,
    pub(super) wakes: Vec<Sender<()>>,
}

impl Notification {
    pub(super) fn wake(self) {
        for ready in self.wakes {
            ready.send(());
        }
    }
}

pub(super) struct AsyncRegistration {
    ticket: Ticket,
    ready: Receiver<()>,
    backing: Option<Arc<SharedMemory>>,
}

impl AsyncRegistration {
    pub(super) fn new(ticket: Ticket, ready: Receiver<()>) -> Self {
        Self { ticket, ready, backing: None }
    }

    async fn ready(mut self) {
        (&mut self.ready).await;
    }
}

impl Drop for AsyncRegistration {
    fn drop(&mut self) {
        self.ticket.take();
    }
}

struct WaitRoot<'i> {
    realm: ScopeGlobal<'i, ContextBrand>,
    resolve: ScopeGlobal<'i, ValueBrand>,
    timer: Option<u64>,
}

#[derive(Default)]
pub(crate) struct AsyncWaits<'i> {
    next: Cell<u64>,
    inbox: Arc<Inbox>,
    roots: RefCell<BTreeMap<u64, WaitRoot<'i>>>,
}

impl<'scope> Scope<'scope, '_> {
    fn settle_wait(&mut self, id: u64, result: WaitResult) -> Result<(), Error> {
        let Some(root) = self.async_waits.roots.borrow_mut().remove(&id) else { return Ok(()) };
        if let Some(timer) = root.timer {
            self.cancel_after(timer);
        }
        let realm = self.mc.stash::<ContextBrand>(self.context);
        self.context = self.mc.fetch(&root.realm);
        let resolver = self.local(&root.resolve);
        let result = self.string(result.text()).into();
        let outcome = self.call(resolver, Value::Undefined, &[result]).map(drop);
        self.context = self.mc.fetch(&realm);
        outcome
    }

    fn drain_waits(&mut self) -> Result<(), Error> {
        let completed = self.async_waits.inbox.take();
        for (id, result) in completed {
            self.settle_wait(id, result)?;
        }
        Ok(())
    }

    pub fn notify_waiters(&mut self, buffer: JsObject<'scope>, at: usize, limit: usize) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let mut notification = {
            let object = buffer.borrow();
            let ObjectKind::ArrayBuffer(buffer) = &object.kind else { return Ok(0) };
            let Some(memory) = buffer.bytes().and_then(Backing::shared) else { return Ok(0) };
            memory.notify_from(at, limit, Some(&self.async_waits.inbox))
        };
        let result = notification.local.drain(..).try_for_each(|id| self.settle_wait(id, WaitResult::Ok));
        let count = notification.count;
        notification.wake();
        result.map(|()| count)
    }

    pub fn wait_async(&mut self, memory: Arc<SharedMemory>, at: usize, size: usize, expected: u64, timeout: Option<Duration>) -> Result<Value<'scope>, Error> {
        let id = self.async_waits.next.get();
        self.async_waits.next.set(id.checked_add(1).expect("async waiter IDs are not reused"));
        let key = WaitKey { inbox: Arc::clone(&self.async_waits.inbox), id };
        let mut pending = match memory.waiters.get_or_init(Arc::default).register_async(Place { at, size, expected }, |size| memory.read(at, size), timeout, key) {
            Ok(pending) => pending,
            Err(result) => return self.wait_object(false, self.string(result.text()).into()),
        };
        if self.spawned.is_none() {
            return Err(self.throw(ErrorKind::Type, "Atomics.waitAsync requires an agent event loop"));
        }
        let promise = self.new_promise();
        let (resolve, reject) = self.promise_resolvers(promise);
        let timer = if let Some(delay) = timeout {
            let (timer_promise, timer_id) = self.after(delay, false)?;
            let ticket = pending.ticket.clone();
            self.on_settled(
                timer_promise.into(),
                HostReaction::new(move |scope, _, _| {
                    if let Some(ready) = ticket.take() {
                        ready.send(());
                        scope.settle_wait(id, WaitResult::TimedOut)?;
                    }
                    Ok(())
                }),
            )?;
            Some(timer_id)
        } else {
            None
        };
        self.async_waits.roots.borrow_mut().insert(id, WaitRoot { realm: self.mc.stash::<ContextBrand>(self.context), resolve: self.global(resolve.into()), timer });
        pending.backing = Some(memory);
        let future = Box::pin(async move {
            pending.ready().await;
            let settle: Settle = Box::new(|scope| {
                scope.drain_waits()?;
                Ok(Value::Undefined)
            });
            settle
        });
        // The registered resolver is invoked in its original realm before the job's
        // generic completion invokes the same (idempotent) resolver.
        let job = AsyncJob::new(self.global(resolve.into()), self.global(reject.into()), future).unref();
        assert!(self.spawn(job).is_ok(), "the agent has an event loop");
        self.wait_object(true, promise.into())
    }

    fn wait_object(&mut self, pending: bool, value: Value<'scope>) -> Result<Value<'scope>, Error> {
        let result = self.object();
        self.define(result, "async", Property::data(Value::Bool(pending)))?;
        self.define(result, "value", Property::data(value))?;
        Ok(result.into())
    }
}
