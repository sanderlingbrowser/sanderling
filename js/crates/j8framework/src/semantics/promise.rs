use crate::ValueKind;
use alloc::vec::Vec;

use crate::ScopeLocal;

use crate::{Capability, Error, ErrorKind, HostReaction, Job, JsObject, ObjectData, ObjectKind, Reaction, Request, Resume, Scope, Settled, Static, Step, Value};

impl<'scope> Scope<'scope, '_> {
    pub fn new_promise(&self) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::Promise { state: Settled::Pending, reactions: Vec::new(), handled: false }, proto: Some(self.context.promise_proto), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn is_promise(v: Value<'scope>) -> bool {
        matches!(v.kind(), ValueKind::Object(o) if matches!(o.borrow().kind, ObjectKind::Promise { .. }))
    }

    pub fn promise_state(v: Value<'scope>) -> Option<Settled<'scope>> {
        match &v.as_object()?.borrow().kind {
            ObjectKind::Promise { state, .. } => Some(*state),
            _ => None,
        }
    }

    pub fn promise_resolvers(&self, promise: JsObject<'scope>) -> (JsObject<'scope>, JsObject<'scope>) {
        let done = self.mc.alloc(core::sync::atomic::AtomicBool::new(false));
        let make = |reject| {
            let f = ObjectData { kind: ObjectKind::Resolver { promise, reject, done }, proto: Some(self.context.function_proto), ..ObjectData::default() }.alloc(self.mc);
            self.context.name_function(self.mc, f, "", Some(1));
            f
        };
        (make(false), make(true))
    }

    pub fn run_resolver(&mut self, f: JsObject<'scope>, value: Value<'scope>) -> Result<Value<'scope>, Error> {
        let ObjectKind::Resolver { promise, reject, done } = f.borrow().kind else { unreachable!("a resolver function") };
        if !done.swap(true, core::sync::atomic::Ordering::AcqRel) {
            if reject {
                self.reject_promise(promise, value);
            } else {
                self.resolve_promise(promise, value)?;
            }
        }
        Ok(Value::Undefined)
    }

    pub fn enqueue_job(&self, job: Job<'scope>) {
        if let Some(job) = self.platform.take_job(self, job) {
            self.context.jobs.push(self.mc, job);
        }
    }

    fn settle(&mut self, promise: JsObject<'scope>, value: Value<'scope>, rejected: bool) {
        let (reactions, handled) = {
            let mut d = promise.borrow_mut(self.mc);
            let ObjectKind::Promise { state, reactions, handled } = &mut d.kind else { return };
            if !matches!(state, Settled::Pending) {
                return;
            }
            *state = if rejected { Settled::Rejected(value) } else { Settled::Fulfilled(value) };
            (core::mem::take(reactions), *handled)
        };
        if rejected && !handled && !self.platform.rejection(self, promise, false) {
            self.context.rejections.push(self.mc, promise);
        }
        for reaction in reactions {
            self.enqueue_job(Job::Reaction { reaction, value, rejected });
        }
    }

    pub fn set_promise_handled(&self, promise: JsObject<'scope>, handled: bool) {
        if let ObjectKind::Promise { handled: h, .. } = &mut promise.borrow_mut(self.mc).kind {
            *h = handled;
        }
    }

    pub fn reject_promise(&mut self, promise: JsObject<'scope>, reason: Value<'scope>) {
        self.settle(promise, reason, true);
    }

    pub fn resolve_promise(&mut self, promise: JsObject<'scope>, value: Value<'scope>) -> Result<(), Error> {
        if let Some(o) = value.as_object() {
            if ScopeLocal::ptr_eq(o, promise) {
                let e = self.error(ErrorKind::Type, "Chaining cycle detected for promise");
                self.reject_promise(promise, e.into());
                return Ok(());
            }
            let then = match self.get_named(value, "then") {
                Ok(t) => t,
                Err(Error::Exception) => {
                    let reason = self.take_exception();
                    self.reject_promise(promise, reason);
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            if self.is_callable(then) {
                self.enqueue_job(Job::Thenable { promise, thenable: value, then });
                return Ok(());
            }
        }
        self.settle(promise, value, false);
        Ok(())
    }

    pub fn perform_then(&mut self, promise: JsObject<'scope>, reaction: Reaction<'scope>) {
        let mut handled_late = false;
        let settled = {
            let mut d = promise.borrow_mut(self.mc);
            let ObjectKind::Promise { state, reactions, handled } = &mut d.kind else { return };
            let late = !core::mem::replace(handled, true) && matches!(state, Settled::Rejected(_));
            if late {
                handled_late = true;
            }
            match *state {
                Settled::Pending => {
                    reactions.push(reaction);
                    None
                }
                Settled::Fulfilled(v) => Some((v, false)),
                Settled::Rejected(v) => Some((v, true)),
            }
        };
        if handled_late {
            self.platform.rejection(self, promise, true);
        }
        if let Some((value, rejected)) = settled {
            self.enqueue_job(Job::Reaction { reaction, value, rejected });
        }
    }

    pub fn on_settled(&mut self, v: Value<'scope>, reaction: HostReaction) -> Result<(), Error> {
        let p = self.promise_resolve(v)?;
        let hook = self.mc.alloc(Static(j8lockfree::AtomicRefCell::new(Some(reaction))));
        self.perform_then(p, Reaction::Host { hook });
        Ok(())
    }

    pub fn promise_resolve(&mut self, v: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        if let Some(o) = v.as_object()
            && Self::is_promise(v)
            && matches!((self.get_named(v, "constructor")?).kind(), ValueKind::Object(c) if ScopeLocal::ptr_eq(c, self.context.promise_ctor))
        {
            return Ok(o);
        }
        let p = self.new_promise();
        self.resolve_promise(p, v)?;
        Ok(p)
    }

    pub fn drive(&mut self, coroutine: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<(), Error> {
        self.drive_in(coroutine, mode, value, false)
    }

    fn drive_in(&mut self, coroutine: JsObject<'scope>, mode: Resume, value: Value<'scope>, safe: bool) -> Result<(), Error> {
        let (promise, async_generator) = match &coroutine.borrow().kind {
            ObjectKind::Coroutine(c) => (c.promise, c.requests.is_some()),
            _ => (None, false),
        };
        if async_generator {
            return self.drive_async_generator_in(coroutine, mode, value, safe);
        }
        let mut held = [promise.map_or(Value::Undefined, Value::Object)];
        let step = self.reenter(safe, &mut held, |a| a.resume(coroutine, mode, value));
        self.driven(held[0].as_object(), step)
    }

    fn reenter<R>(&mut self, safe: bool, held: &mut [Value<'scope>], f: impl FnOnce(&mut Self) -> R) -> R {
        if safe { self.holding(held, f).0 } else { f(self) }
    }

    pub fn driven(&mut self, promise: Option<JsObject<'scope>>, step: Result<Step<'scope>, Error>) -> Result<(), Error> {
        match step {
            Ok(_) => Ok(()),
            Err(Error::Exception) => {
                let reason = self.take_exception();
                if let Some(p) = promise {
                    self.reject_promise(p, reason);
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn async_generator_enqueue(&mut self, coroutine: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let promise = self.new_promise();
        let idle = {
            let mut d = coroutine.borrow_mut(self.mc);
            let ObjectKind::Coroutine(c) = &mut d.kind else { unreachable!("an async generator") };
            let Some(q) = &mut c.requests else { unreachable!("an async generator") };
            q.push_back(Request { mode, value, promise });
            q.len() == 1
        };
        if idle {
            self.drive_async_generator_in(coroutine, mode, value, false)?;
        }
        Ok(promise)
    }

    fn settle_request(&mut self, coroutine: JsObject<'scope>, outcome: Result<(Value<'scope>, bool), Value<'scope>>, safe: bool) -> Result<(), Error> {
        let (done_req, next) = {
            let mut d = coroutine.borrow_mut(self.mc);
            let ObjectKind::Coroutine(c) = &mut d.kind else { unreachable!("an async generator") };
            let Some(q) = &mut c.requests else { unreachable!("an async generator") };
            (q.pop_front(), q.front().copied())
        };
        if let Some(req) = done_req {
            match outcome {
                Ok((v, done)) => {
                    let r = self.iter_result(v, done);
                    self.resolve_promise(req.promise, r.into())?;
                }
                Err(reason) => self.reject_promise(req.promise, reason),
            }
        }
        match next {
            Some(n) => self.drive_async_generator_in(coroutine, n.mode, n.value, safe),
            None => Ok(()),
        }
    }

    fn drive_async_generator_in(&mut self, coroutine: JsObject<'scope>, mode: Resume, value: Value<'scope>, safe: bool) -> Result<(), Error> {
        let mut held = [Value::Object(coroutine)];
        let step = self.reenter(safe, &mut held, |a| a.resume(coroutine, mode, value));
        let Some(coroutine) = held[0].as_object() else { unreachable!("an async generator") };
        match step {
            Ok(Step::Await(v)) => match self.promise_resolve(v) {
                Ok(p) => {
                    self.perform_then(p, Reaction::Await { coroutine });
                    Ok(())
                }
                Err(Error::Exception) => {
                    let reason = self.take_exception();
                    self.drive_async_generator_in(coroutine, Resume::Throw, reason, safe)
                }
                Err(e) => Err(e),
            },
            Ok(Step::Yield(v)) => self.settle_request(coroutine, Ok((v, false)), safe),
            Ok(Step::Done(v)) => self.settle_request(coroutine, Ok((v, true)), safe),
            Err(Error::Exception) => {
                let reason = self.take_exception();
                self.settle_request(coroutine, Err(reason), safe)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn run_job(&mut self, job: Job<'scope>) -> Result<(), Error> {
        self.run_job_in(job, false)
    }

    pub fn run_job_safe(&mut self, job: Job<'scope>) -> Result<(), Error> {
        self.run_job_in(job, true)
    }

    fn run_job_in(&mut self, job: Job<'scope>, safe: bool) -> Result<(), Error> {
        match job {
            Job::Reaction { reaction: Reaction::Await { coroutine }, value, rejected } => self.drive_in(coroutine, if rejected { Resume::Throw } else { Resume::Next }, value, safe),
            Job::Reaction { reaction: Reaction::Host { hook }, value, rejected } => match hook.0.try_borrow_mut().and_then(|mut h| h.take()) {
                Some(reaction) => (reaction.0)(self, value, rejected),
                None => Ok(()),
            },
            Job::Reaction { reaction: Reaction::Module { module }, value, rejected } => {
                let mut evaluation = self.module_settled(module, value, rejected)?;
                self.run_evaluation(&mut evaluation)
            }
            Job::Reaction { reaction: Reaction::Then { on_fulfilled, on_rejected, capability }, value, rejected } => {
                let handler = if rejected { on_rejected } else { on_fulfilled };
                let mut held = capability.map_or([Value::Undefined; 3], |c| [c.promise, c.resolve, c.reject]);
                let outcome = if self.is_callable(handler) {
                    self.reenter(safe, &mut held, |a| a.call(handler, Value::Undefined, &[value]))
                } else if rejected {
                    Err(self.throw_value(value))
                } else {
                    Ok(value)
                };
                let capability = capability.map(|_| Capability { promise: held[0], resolve: held[1], reject: held[2] });
                self.reacted_in(capability, outcome, safe)
            }
            Job::Import { module, promise } => {
                let mut evaluation = self.start_import(module, promise);
                self.run_evaluation(&mut evaluation)
            }
            Job::Cleanup { registry, held } => {
                let cleanup = match &registry.borrow().kind {
                    ObjectKind::FinalizationRegistry { cleanup, .. } => *cleanup,
                    _ => return Ok(()),
                };
                self.reenter(safe, &mut [], |a| a.call(cleanup, Value::Undefined, &[held])).map(drop)
            }
            Job::Thenable { promise, thenable, then } => {
                let (resolve, reject) = self.promise_resolvers(promise);
                let mut held = [Value::Object(reject)];
                match self.reenter(safe, &mut held, |a| a.call(then, thenable, &[resolve.into(), reject.into()])) {
                    Ok(_) => Ok(()),
                    Err(Error::Exception) => {
                        let reason = self.take_exception();
                        let Some(reject) = held[0].as_object() else { unreachable!("a promise's reject function") };
                        self.run_resolver(reject, reason).map(drop)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    pub fn reacted(&mut self, capability: Option<Capability<'scope>>, outcome: Result<Value<'scope>, Error>) -> Result<(), Error> {
        self.reacted_in(capability, outcome, false)
    }

    fn reacted_in(&mut self, capability: Option<Capability<'scope>>, outcome: Result<Value<'scope>, Error>, safe: bool) -> Result<(), Error> {
        let outcome = match outcome {
            Ok(r) => Ok(r),
            Err(Error::Exception) => Err(self.take_exception()),
            Err(e) => return Err(e),
        };
        let Some(cap) = capability else { return Ok(()) };
        let r = match outcome {
            Ok(r) => self.reenter(safe, &mut [], |a| a.call(cap.resolve, Value::Undefined, &[r])),
            Err(reason) => self.reenter(safe, &mut [], |a| a.call(cap.reject, Value::Undefined, &[reason])),
        };
        match r {
            Ok(_) => Ok(()),
            Err(Error::Exception) => {
                self.take_exception();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Whether a microtask or the report of a rejection waits.
    pub fn has_jobs(&self) -> bool {
        !self.context.jobs.is_empty() || !self.context.rejections.is_empty()
    }

    pub fn next_job(&mut self) -> Option<Job<'scope>> {
        loop {
            if let Some(job) = self.context.jobs.pop(self.mc) {
                return Some(job);
            }
            if !self.report_rejections() && !self.finalization_due() {
                return None;
            }
        }
    }

    pub fn run_jobs(&mut self) -> Result<(), Error> {
        while let Some(job) = self.next_job() {
            self.run_job(job)?;
        }
        Ok(())
    }

    pub fn run_jobs_safe(&mut self) -> Result<(), Error> {
        while let Some(job) = self.next_job() {
            self.run_job_safe(job)?;
        }
        Ok(())
    }

    fn report_rejections(&mut self) -> bool {
        let mut reported = false;
        let platform = self.platform;
        while let Some(promise) = self.context.rejections.pop(self.mc) {
            let ObjectKind::Promise { state: Settled::Rejected(reason), handled: false, .. } = promise.borrow().kind else { continue };
            platform.unhandled_rejection(self, promise, reason);
            reported = true;
        }
        reported
    }
}
