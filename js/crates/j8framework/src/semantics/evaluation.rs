use alloc::vec::Vec;

use crate::{Error, JsObject, ModuleStatus, NativeClosure, ObjectData, ObjectKind, Reaction, Scope, Value};

/// Modules being evaluated: which bodies ran and which come next. Whoever drives it calls the bodies, so an evaluation can stop inside any of them
/// and go on later.
#[derive(Debug, Default)]
pub struct Evaluating {
    root: u32,
    /// Going over the graph below `root`; otherwise over `waiting`.
    graph: bool,
    /// Entered and not in a finished cycle yet.
    stack: Vec<u32>,
    visits: Vec<Visit>,
    index: u32,
    entering: Option<u32>,
    /// Closed, but the module that imports it has not looked at it.
    closed: Option<u32>,
    running: Option<u32>,
    /// Modules whose last dependency settled, the next one last.
    waiting: Vec<u32>,
}

#[derive(Debug)]
struct Visit {
    module: u32,
    /// The next of the modules it imports.
    next: usize,
    /// The modules to evaluate before it, where those are not simply the ones it imports.
    before: Option<Vec<u32>>,
}

struct Import;

#[expect(clippy::unnecessary_wraps, reason = "reactions share the ClosureFn signature; Result can't be dropped just because one cannot fail")]
impl Import {
    const NAMESPACE: usize = 0;
    const PROMISE: usize = 1;
    const LEFT: usize = 2;

    fn slot(me: JsObject<'_>, i: usize) -> Value<'_> {
        match &me.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots.get(i).copied().unwrap_or_default(),
            _ => Value::Undefined,
        }
    }

    fn fulfilled<'scope>(a: &mut Scope<'scope, '_>, me: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(promise) = Self::slot(me, Self::PROMISE).as_object() {
            a.resolve_promise(promise, Self::slot(me, Self::NAMESPACE))?;
        }
        Ok(Value::Undefined)
    }

    /// One of several evaluations that an import waits for is over.
    fn one_fulfilled<'scope>(a: &mut Scope<'scope, '_>, me: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(left) = Self::slot(me, Self::LEFT).as_object() {
            let n = left.elements().get(0).and_then(|n| n.as_number()).unwrap_or_default() - 1.0;
            left.elements().set(a.mc, 0, n.into());
            if n == 0.0 {
                return Self::fulfilled(a, me, this, args);
            }
        }
        Ok(Value::Undefined)
    }

    fn rejected<'scope>(a: &mut Scope<'scope, '_>, me: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(promise) = Self::slot(me, Self::PROMISE).as_object() {
            a.reject_promise(promise, args.first().copied().unwrap_or_default());
        }
        Ok(Value::Undefined)
    }
}

impl<'scope> Scope<'scope, '_> {
    /// Evaluates `m` and what it imports before returning, or up to their first `await`: the promise of the evaluation.
    pub fn evaluate_module(&mut self, m: u32) -> Result<JsObject<'scope>, Error> {
        let mut evaluation = self.start_evaluation(m);
        self.run_evaluation(&mut evaluation)?;
        Ok(self.evaluation_promise(m))
    }

    /// Runs every body `evaluation` has left, one inside the other's caller.
    pub(crate) fn run_evaluation(&mut self, evaluation: &mut Evaluating) -> Result<(), Error> {
        while let Some(body) = self.next_module(evaluation)? {
            let r = self.call_safe(body.into(), Value::Undefined, &[]);
            self.module_ran(evaluation, r)?;
        }
        Ok(())
    }

    /// The module whose promise tells of `m`'s evaluation: the root of the cycle it was evaluated in.
    fn evaluation_root(&self, m: u32) -> u32 {
        let record = &self.modules()[m as usize];
        match record.status {
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => record.evaluation.cycle_root.unwrap_or(m),
            _ => m,
        }
    }

    /// The promise of the evaluation [`Scope::start_evaluation`] started.
    pub fn evaluation_promise(&self, m: u32) -> JsObject<'scope> {
        let Some(promise) = self.modules()[self.evaluation_root(m) as usize].capability else { unreachable!("the evaluation started") };
        promise
    }

    /// Starts evaluating `m`; an evaluation that already started has nothing left to run. The caller runs the bodies one at a time: each that
    /// [`Scope::next_module`] gives, then [`Scope::module_ran`] with what came of it.
    pub fn start_evaluation(&mut self, m: u32) -> Evaluating {
        let root = self.evaluation_root(m);
        let mut evaluation = Evaluating { root, ..Evaluating::default() };
        if self.modules()[root as usize].capability.is_none() {
            let promise = self.new_promise();
            self.update_module(root, |r| r.capability = Some(promise));
            evaluation.graph = true;
            evaluation.entering = Some(root);
        }
        evaluation
    }

    /// The next body to call, as a function without arguments, or None when all have run.
    pub fn next_module(&mut self, e: &mut Evaluating) -> Result<Option<JsObject<'scope>>, Error> {
        let next = if e.graph { self.next_in_graph(e) } else { Ok(self.next_waiting(e)) };
        let next = match next {
            Err(Error::Exception) => {
                self.evaluation_failed(e);
                None
            }
            next => next?,
        };
        e.running = next;
        Ok(next.map(|m| self.modules()[m as usize].function))
    }

    /// Takes what came of the body [`Scope::next_module`] gave last.
    pub fn module_ran(&mut self, e: &mut Evaluating, r: Result<Value<'scope>, Error>) -> Result<(), Error> {
        let Some(m) = e.running.take() else { unreachable!("a body ran") };
        let asynchronous = self.modules()[m as usize].info.top_level_await;
        let r = match r {
            Ok(done) if asynchronous => self.promise_resolve(done).map(|p| self.perform_then(p, Reaction::Module { module: m, home: p })),
            Ok(_) if e.graph => Ok(()),
            Ok(_) => self.module_evaluated(m),
            Err(error) => Err(error),
        };
        match r {
            Ok(()) if e.graph => {
                self.module_closed(e, m);
                Ok(())
            }
            Err(Error::Exception) if e.graph => {
                self.evaluation_failed(e);
                Ok(())
            }
            Err(Error::Exception) => {
                let error = self.take_exception();
                self.async_module_rejected(m, error);
                Ok(())
            }
            r => r,
        }
    }

    fn evaluation_failed(&mut self, e: &mut Evaluating) {
        let error = self.take_exception();
        for s in core::mem::take(&mut e.stack) {
            self.update_module(s, |r| {
                r.status = ModuleStatus::Evaluated;
                r.error = Some(error);
            });
        }
        e.visits.clear();
        e.graph = false;
        let promise = self.modules()[e.root as usize].capability;
        if let Some(promise) = promise {
            self.reject_promise(promise, error);
        }
    }

    fn check_sync_graph(&self, m: u32, seen: &mut Vec<u32>) -> Result<(), Error> {
        if seen.contains(&m) {
            return Ok(());
        }
        seen.push(m);
        let (top_level_await, status, requested) = {
            let r = &self.modules()[m as usize];
            (r.info.top_level_await, r.status, r.requested.clone())
        };
        if top_level_await || status == ModuleStatus::EvaluatingAsync {
            return Err(self.throw(crate::ErrorKind::Type, "require() of an ES module with top-level await; use import()"));
        }
        if status == ModuleStatus::Evaluating {
            return Err(self.throw(crate::ErrorKind::Type, "require() cannot re-enter an ES module that is currently evaluating"));
        }
        for req in requested {
            self.check_sync_graph(req, seen)?;
        }
        Ok(())
    }

    /// Evaluate module `m` synchronously and return its namespace object, for `require(esm)`.
    /// Rejects graphs with top-level `await` or currently evaluating modules before executing any code.
    pub fn evaluate_module_sync(&mut self, m: u32) -> Result<JsObject<'scope>, Error> {
        self.check_evaluates_at_once(m)?;
        self.evaluate_module(m)?;
        self.evaluated_namespace(m)
    }

    /// Fails when `m` or a module it imports awaits at its top level.
    pub fn check_evaluates_at_once(&self, m: u32) -> Result<(), Error> {
        self.check_sync_graph(m, &mut Vec::new())
    }

    /// The namespace of `m`, whose evaluation has run, or what it threw.
    pub fn evaluated_namespace(&mut self, m: u32) -> Result<JsObject<'scope>, Error> {
        let promise = self.evaluation_promise(m);
        self.set_promise_handled(promise, true);
        match Scope::promise_state(promise.into()) {
            Some(crate::Settled::Fulfilled(_)) => Ok(self.module_namespace(m)),
            Some(crate::Settled::Rejected(reason)) => Err(self.throw_value(reason)),
            Some(crate::Settled::Pending) | None => Err(self.throw(crate::ErrorKind::Type, "require() of an ES module with top-level await; use import()")),
        }
    }

    /// As [`Scope::start_evaluation`] for `import(…)`, whose `promise` gets the namespace.
    pub fn start_import(&mut self, m: u32, promise: JsObject<'scope>) -> Evaluating {
        let evaluation = self.start_evaluation(m);
        self.import_evaluated(self.evaluation_promise(m), m, promise);
        evaluation
    }

    fn import_evaluated(&mut self, evaluation: JsObject<'scope>, m: u32, promise: JsObject<'scope>) {
        let slots = alloc::vec![self.module_namespace(m).into(), promise.into()];
        let on_fulfilled = self.import_reaction(Import::fulfilled, slots.clone());
        let on_rejected = self.import_reaction(Import::rejected, slots);
        self.perform_then(evaluation, Reaction::Then { on_fulfilled: on_fulfilled.into(), on_rejected: on_rejected.into(), capability: None });
    }

    fn import_reaction(&self, f: crate::ClosureFn, slots: Vec<Value<'scope>>) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::NativeClosure(NativeClosure { f, slots, constructor: false, constant: false, quiet: None }), proto: Some(self.context.function_proto), ..ObjectData::default() }.alloc(self.mc)
    }

    /// The spec's InnerModuleEvaluation with its recursion in `e`: goes on to the next body that is due.
    fn next_in_graph(&mut self, e: &mut Evaluating) -> Result<Option<u32>, Error> {
        loop {
            if let Some(m) = e.closed.take() {
                self.dependency_seen(e, m)?;
            }
            if let Some(m) = e.entering.take()
                && !self.module_entered(e, m)?
            {
                self.dependency_seen(e, m)?;
            }
            let Some(visit) = e.visits.last_mut() else {
                e.graph = false;
                let (order, promise) = {
                    let record = &self.modules()[e.root as usize];
                    (record.evaluation.order, record.capability)
                };
                if order.is_none()
                    && let Some(promise) = promise
                {
                    self.resolve_promise(promise, Value::Undefined)?;
                }
                return Ok(None);
            };
            let m = visit.module;
            let required = match &visit.before {
                Some(before) => before.get(visit.next).copied(),
                None => self.modules()[m as usize].requested.get(visit.next).copied(),
            };
            if required.is_some() {
                visit.next += 1;
                e.entering = required;
                continue;
            }
            let (pending, top_level_await) = {
                let record = &self.modules()[m as usize];
                (record.evaluation.pending, record.info.top_level_await)
            };
            if pending > 0 || top_level_await {
                let order = self.context.async_evaluation_order.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                self.update_module(m, |r| r.evaluation.order = Some(order));
            }
            if pending == 0 {
                return Ok(Some(m));
            }
            self.module_closed(e, m);
        }
    }

    /// Starts on `m`; false when its evaluation is under way or over.
    fn module_entered(&mut self, e: &mut Evaluating, m: u32) -> Result<bool, Error> {
        let (status, error) = {
            let record = &self.modules()[m as usize];
            (record.status, record.error)
        };
        match status {
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => return error.map_or(Ok(false), |e| Err(self.throw_value(e))),
            ModuleStatus::Evaluating => return Ok(false),
            ModuleStatus::Linked => {}
        }
        let index = e.index;
        self.update_module(m, |r| {
            r.status = ModuleStatus::Evaluating;
            r.evaluation.dfs_index = index;
            r.evaluation.dfs_ancestor = index;
            r.evaluation.pending = 0;
        });
        e.index += 1;
        e.stack.push(m);
        let before = self.evaluated_before(m);
        e.visits.push(Visit { module: m, next: 0, before });
        Ok(true)
    }

    /// What to evaluate before `m`, if one of the modules it imports is not simply evaluated.
    fn evaluated_before(&self, m: u32) -> Option<Vec<u32>> {
        use crate::ImportPhase;
        let (info, requested) = {
            let r = &self.modules()[m as usize];
            if r.info.phases.iter().all(|&p| p == ImportPhase::Evaluation) {
                return None;
            }
            (r.info.clone(), r.requested.clone())
        };
        let mut list = Vec::new();
        for (&required, &phase) in requested.iter().zip(&info.phases) {
            let more = match phase {
                ImportPhase::Evaluation => alloc::vec![required],
                ImportPhase::Defer => self.awaiting_below(required),
                ImportPhase::Source => Vec::new(),
            };
            for m in more {
                if !list.contains(&m) {
                    list.push(m);
                }
            }
        }
        Some(list)
    }

    /// The modules `m` is made of and imports, as far as they are evaluated with it.
    fn imported(&self, m: u32) -> Vec<u32> {
        let r = &self.modules()[m as usize];
        r.requested.iter().zip(&r.info.phases).filter(|&(_, &p)| p != crate::ImportPhase::Source).map(|(&m, _)| m).collect()
    }

    /// Whether `m` and all that is in a cycle with it are evaluated.
    fn cycle_evaluated(&self, m: u32) -> bool {
        let modules = self.modules();
        let root = modules[m as usize].evaluation.cycle_root.unwrap_or(m);
        modules[root as usize].status == ModuleStatus::Evaluated
    }

    /// The modules with an `await` of their own that `m` needs: they cannot wait until `m` is evaluated in the middle of a script.
    fn awaiting_below(&self, m: u32) -> Vec<u32> {
        let (mut seen, mut found) = (Vec::new(), Vec::new());
        let mut left = alloc::vec![m];
        while let Some(m) = left.pop() {
            if seen.contains(&m) {
                continue;
            }
            seen.push(m);
            if self.modules()[m as usize].status == ModuleStatus::Evaluating || self.cycle_evaluated(m) {
                continue;
            }
            if self.modules()[m as usize].info.top_level_await {
                found.push(m);
                continue;
            }
            left.extend(self.imported(m).into_iter().rev());
        }
        found
    }

    /// Evaluates the module of a deferred namespace, unless that happened already.
    pub(crate) fn evaluate_deferred(&mut self, m: u32) -> Result<(), Error> {
        if self.modules()[m as usize].kind != crate::ModuleKind::Host || self.modules()[m as usize].status != ModuleStatus::Evaluated {
            let mut seen = Vec::new();
            let mut left = alloc::vec![m];
            while let Some(m) = left.pop() {
                if seen.contains(&m) {
                    continue;
                }
                seen.push(m);
                if self.cycle_evaluated(m) {
                    continue;
                }
                let (status, top_level_await) = {
                    let r = &self.modules()[m as usize];
                    (r.status, r.info.top_level_await)
                };
                if status != ModuleStatus::Linked || top_level_await {
                    return Err(self.throw(crate::ErrorKind::Type, "a deferred module cannot be evaluated while it or one that it imports is being evaluated"));
                }
                left.extend(self.imported(m));
            }
        }
        let error = self.modules()[m as usize].error;
        if let Some(error) = error {
            return Err(self.throw_value(error));
        }
        if self.modules()[m as usize].status == ModuleStatus::Evaluated {
            return Ok(());
        }
        let promise = self.evaluate_module(m)?;
        self.set_promise_handled(promise, true);
        match Scope::promise_state(promise.into()) {
            Some(crate::Settled::Rejected(reason)) => Err(self.throw_value(reason)),
            _ => Ok(()),
        }
    }

    /// `import.defer(…)`: `promise` gets the deferred namespace once what cannot wait is evaluated.
    pub fn start_deferred_import(&mut self, m: u32, promise: JsObject<'scope>) -> Result<(), Error> {
        let list = self.awaiting_below(m);
        let ns = self.deferred_namespace(m);
        if list.is_empty() {
            return self.resolve_promise(promise, ns.into());
        }
        #[expect(clippy::cast_precision_loss, reason = "few modules")]
        let left = self.array(alloc::vec![Value::from(list.len() as f64)]);
        let slots = alloc::vec![ns.into(), promise.into(), left.into()];
        for dependency in list {
            let evaluation = self.evaluate_module(dependency)?;
            let on_fulfilled = self.import_reaction(Import::one_fulfilled, slots.clone());
            let on_rejected = self.import_reaction(Import::rejected, slots.clone());
            self.perform_then(evaluation, Reaction::Then { on_fulfilled: on_fulfilled.into(), on_rejected: on_rejected.into(), capability: None });
        }
        Ok(())
    }

    /// The module on top of `e` is done with `required`, one of those it imports.
    fn dependency_seen(&mut self, e: &Evaluating, required: u32) -> Result<(), Error> {
        let Some(&Visit { module: m, .. }) = e.visits.last() else { return Ok(()) };
        let (status, evaluation) = {
            let r = &self.modules()[required as usize];
            (r.status, r.evaluation)
        };
        let dependency = if status == ModuleStatus::Evaluating {
            let ancestor = evaluation.dfs_ancestor;
            self.update_module(m, |r| r.evaluation.dfs_ancestor = r.evaluation.dfs_ancestor.min(ancestor));
            required
        } else {
            let root = evaluation.cycle_root.unwrap_or(required);
            let error = self.modules()[root as usize].error;
            if let Some(e) = error {
                return Err(self.throw_value(e));
            }
            root
        };
        if self.modules()[dependency as usize].evaluation.order.is_some() {
            self.update_module(m, |r| r.evaluation.pending += 1);
            self.update_module(dependency, |r| r.async_parents.push(m));
        }
        Ok(())
    }

    /// Nothing is left to do for `m`, on top of `e`: with it ends the cycle it is the root of.
    fn module_closed(&mut self, e: &mut Evaluating, m: u32) {
        let evaluation = self.modules()[m as usize].evaluation;
        if evaluation.dfs_ancestor == evaluation.dfs_index {
            while let Some(s) = e.stack.pop() {
                let status = if self.modules()[s as usize].evaluation.order.is_some() { ModuleStatus::EvaluatingAsync } else { ModuleStatus::Evaluated };
                self.update_module(s, |r| {
                    r.status = status;
                    r.evaluation.cycle_root = Some(m);
                });
                if s == m {
                    break;
                }
            }
        }
        e.visits.pop();
        e.closed = Some(m);
    }

    fn gather_available_ancestors(&mut self, m: u32, list: &mut Vec<u32>) {
        let parents = self.modules()[m as usize].async_parents.clone();
        for parent in parents {
            let (root, pending, top_level_await) = {
                let record = &self.modules()[parent as usize];
                (record.evaluation.cycle_root.unwrap_or(parent), record.evaluation.pending, record.info.top_level_await)
            };
            if list.contains(&parent) || self.modules()[root as usize].error.is_some() {
                continue;
            }
            let pending = pending.saturating_sub(1);
            self.update_module(parent, |r| r.evaluation.pending = pending);
            if pending == 0 {
                list.push(parent);
                if !top_level_await {
                    self.gather_available_ancestors(parent, list);
                }
            }
        }
    }

    /// The body of `m`, which awaited, has settled: what is left to evaluate is the modules that waited for it.
    pub fn module_settled(&mut self, m: u32, value: Value<'scope>, rejected: bool) -> Result<Evaluating, Error> {
        let mut evaluation = Evaluating { root: m, ..Evaluating::default() };
        if rejected {
            self.async_module_rejected(m, value);
        } else if self.modules()[m as usize].status != ModuleStatus::Evaluated {
            self.module_evaluated(m)?;
            let mut list = Vec::new();
            self.gather_available_ancestors(m, &mut list);
            list.sort_by_key(|&x| core::cmp::Reverse(self.modules()[x as usize].evaluation.order));
            evaluation.waiting = list;
        }
        Ok(evaluation)
    }

    fn next_waiting(&self, e: &mut Evaluating) -> Option<u32> {
        while let Some(m) = e.waiting.pop() {
            if self.modules()[m as usize].status != ModuleStatus::Evaluated {
                return Some(m);
            }
        }
        None
    }

    fn module_evaluated(&mut self, m: u32) -> Result<(), Error> {
        self.update_module(m, |r| {
            r.evaluation.order = None;
            r.status = ModuleStatus::Evaluated;
        });
        let capability = self.modules()[m as usize].capability;
        match capability {
            Some(promise) => self.resolve_promise(promise, Value::Undefined),
            None => Ok(()),
        }
    }

    fn async_module_rejected(&mut self, m: u32, error: Value<'scope>) {
        if self.modules()[m as usize].status == ModuleStatus::Evaluated {
            return;
        }
        self.update_module(m, |r| {
            r.error = Some(error);
            r.status = ModuleStatus::Evaluated;
        });
        let (capability, parents) = {
            let record = &self.modules()[m as usize];
            (record.capability, record.async_parents.clone())
        };
        if let Some(promise) = capability {
            self.reject_promise(promise, error);
        }
        for parent in parents {
            self.async_module_rejected(parent, error);
        }
    }
}
