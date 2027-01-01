/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Promises, and the queue of microtasks, which the embedder empties.

use std::collections::VecDeque;
use std::rc::Rc;

use super::*;
use crate::glue::{JobQueueTraps, RustJobQueue};
use crate::sys::jsval::{ObjectOrNullValue, ObjectValue};

type HandleObject = root::JS::HandleObject;
type HandleValue = root::JS::HandleValue;

/// A microtask that waits.
pub(crate) enum Task {
    /// The engine's own.
    Job(Job),
    /// The embedder's: a private value it understands.
    Host(JSVal),
}

pub(crate) struct Job {
    job: f::Job<'static>,
    realm: Rc<RealmData>,
    /// What the embedder keeps with a job: the incumbent global and data of its own.
    incumbent: JSVal,
    data: JSVal,
}

impl Job {
    /// Whether the page that queued it is the one it runs in, and the embedder keeps nothing else with it.
    #[inline]
    fn is_at_home(&self) -> bool {
        let incumbent = self.incumbent.to_object_or_null();
        self.data.is_null() && !incumbent.is_null() && incumbent == from_object(self.realm.global())
    }
}

#[derive(Default)]
pub(crate) struct Tasks {
    waiting: RefCell<VecDeque<Task>>,
    /// The job last taken out of the queue. Its `JSMicroTask*` is `token`.
    taken: RefCell<Option<Job>>,
    token: Cell<Option<JSVal>>,
    queue: Cell<*mut RustJobQueue>,
    tracker: Cell<root::JS::PromiseRejectionTrackerCallback>,
    tracker_data: Cell<Data>,
}

impl Tasks {
    pub unsafe fn trace(&self, trc: *mut root::JSTracer) {
        let job = |job: &mut Job| {
            Tracer::trace(trc, &mut job.job);
            job.realm.trace(trc);
            Tracer::value(trc, &mut job.incumbent);
            Tracer::value(trc, &mut job.data);
        };
        for task in self.waiting.borrow_mut().iter_mut() {
            match task {
                Task::Job(j) => job(j),
                Task::Host(v) => {
                    if let Some(trace) = self.traps().and_then(|t| t.traceNonGCThingMicroTask) {
                        trace(trc, v);
                    }
                }
            }
        }
        self.taken.borrow_mut().iter_mut().for_each(job);
        if let Some(mut token) = self.token.get() {
            Tracer::value(trc, &mut token);
            self.token.set(Some(token));
        }
    }

    pub fn clear(&self) {
        self.waiting.borrow_mut().clear();
        self.taken.borrow_mut().take();
        self.token.set(None);
    }

    #[inline]
    fn traps<'a>(&self) -> Option<&'a JobQueueTraps> {
        unsafe { self.queue.get().as_ref() }.map(|q| &q.mTraps)
    }

    /// Queues a job of the engine's.
    pub fn push(&self, cx: &Cx, job: f::Job<'static>) {
        let (mut incumbent, mut data) = (ptr::null_mut(), ptr::null_mut());
        if let Some(get) = self.traps().and_then(|t| t.getHostDefinedData) {
            unsafe { get(cx.as_raw(), handle_mut(&mut incumbent), handle_mut(&mut data)) };
        }
        // Sanderling: fast path when the job's home object belongs to the currently entered realm
        // (99.9% of microtasks) — avoids TLS `REALMS` lookup in `owner_realm`.
        let current_owner = cx.scope().mc.owner();
        let realm = match home(&job) {
            Some(o) => {
                let owner = o.get().owner();
                if owner == current_owner {
                    cx.realm()
                } else {
                    unsafe { owner_realm(owner) }.unwrap_or_else(|| cx.realm())
                }
            }
            None => cx.realm(),
        };
        let job = Job {
            job,
            realm,
            incumbent: ObjectOrNullValue(incumbent),
            data: ObjectOrNullValue(data),
        };
        self.waiting.borrow_mut().push_back(Task::Job(job));
    }

    /// Takes the next task if it is a job of `realm`, at home there.
    #[inline]
    fn next_like(&self, realm: *const RealmData) -> Option<Job> {
        let mut waiting = self.waiting.borrow_mut();
        let like = matches!(
            waiting.front(),
            Some(Task::Job(j)) if ptr::eq(Rc::as_ptr(&j.realm), realm) && j.is_at_home()
        );
        if like {
            match waiting.pop_front() {
                Some(Task::Job(job)) => Some(job),
                _ => None,
            }
        } else {
            None
        }
    }

    /// Tells the embedder that a promise was rejected without a handler, or got one after that.
    pub fn rejection(&self, cx: &Cx, promise: Object, handled: bool) -> bool {
        use root::JS::PromiseRejectionHandlingState as S;
        let Some(tracker) = self.tracker.get() else { return false };
        let promise = from_object(promise);
        let state = if handled { S::Handled } else { S::Unhandled };
        unsafe { tracker(cx.as_raw(), false, handle(&promise), state, self.tracker_data.get()) };
        true
    }
}

/// What the realm of a job is that of: the code it runs, wherever the promise was settled.
fn home<'a>(job: &f::Job<'a>) -> Option<f::JsObject<'a>> {
    use f::Reaction as R;
    match *job {
        f::Job::Reaction { reaction: R::Await { coroutine }, .. } => Some(coroutine),
        f::Job::Reaction { reaction: R::Then { on_fulfilled, on_rejected, capability }, rejected, .. } => {
            let handler = if rejected { on_rejected } else { on_fulfilled };
            handler.as_object().or_else(|| capability.and_then(|c| c.promise.as_object()))
        }
        f::Job::Thenable { promise, then, .. } => Some(then.as_object().unwrap_or(promise)),
        _ => None,
    }
}

pub(crate) unsafe fn CreateJobQueue(aTraps: *const JobQueueTraps) -> *mut RustJobQueue {
    let mTraps = ptr::read(aTraps);
    Box::into_raw(Box::new(RustJobQueue { vtable_: ptr::null(), mTraps, draining: false }))
}

pub(crate) unsafe fn DeleteJobQueue(queue: *mut RustJobQueue) {
    if let Some(cx) = try_current() {
        if cx.tasks.queue.get() == queue {
            cx.tasks.queue.set(ptr::null_mut());
        }
    }
    drop(Box::from_raw(queue));
}

pub(crate) unsafe fn SetJobQueue(cx: *mut root::JSContext, queue: *mut root::JS::JobQueue) {
    Cx::from_raw(cx).tasks.queue.set(queue.cast());
}

pub(crate) unsafe fn GetJobQueue(cx: *mut root::JSContext) -> *mut root::JS::JobQueue {
    Cx::from_raw(cx).tasks.queue.get().cast()
}

pub(crate) unsafe fn SetPromiseRejectionTrackerCallback(
    cx: *mut root::JSContext,
    callback: root::JS::PromiseRejectionTrackerCallback,
    data: Data,
) {
    let tasks = &Cx::from_raw(cx).tasks;
    tasks.tracker.set(callback);
    tasks.tracker_data.set(data);
}

pub(crate) unsafe fn JobQueueIsEmpty(_: *mut root::JSContext) {}

pub(crate) unsafe fn JobQueueMayNotBeEmpty(_: *mut root::JSContext) {}

pub(crate) unsafe fn HasAnyMicroTasks(cx: *mut root::JSContext) -> bool {
    !Cx::from_raw(cx).tasks.waiting.borrow().is_empty()
}

pub(crate) unsafe fn EnqueueMicroTask(
    cx: *mut root::JSContext,
    entry: *const root::JS::GenericMicroTask,
) -> bool {
    Cx::from_raw(cx).tasks.waiting.borrow_mut().push_back(Task::Host(*entry));
    true
}

unsafe fn next(cx: *mut root::JSContext) -> JSVal {
    let tasks = &Cx::from_raw(cx).tasks;
    let task = tasks.waiting.borrow_mut().pop_front();
    match task {
        Some(Task::Host(v)) => v,
        Some(Task::Job(job)) => {
            *tasks.taken.borrow_mut() = Some(job);
            match tasks.token.get() {
                Some(token) => token,
                None => {
                    let token = ObjectValue(JS_NewPlainObject(cx));
                    tasks.token.set(Some(token));
                    token
                }
            }
        }
        None => crate::sys::jsval::NullValue(),
    }
}

pub(crate) unsafe fn JS_DequeueNextMicroTask(
    cx: *mut root::JSContext,
    task: root::JS::MutableHandle<root::JS::GenericMicroTask>,
) {
    *task.ptr = next(cx);
}

pub(crate) unsafe fn DequeueNextRegularMicroTask(
    cx: *mut root::JSContext,
) -> root::JS::GenericMicroTask {
    next(cx)
}

pub(crate) unsafe fn IsJSMicroTask(hv: *const root::JS::GenericMicroTask) -> bool {
    (*hv).is_object()
}

pub(crate) unsafe fn ToMaybeWrappedJSMicroTask(
    genericMicroTask: *const root::JS::GenericMicroTask,
) -> *mut root::JS::JSMicroTask {
    (*genericMicroTask).to_object()
}

pub(crate) unsafe fn GetExecutionGlobalFromJSMicroTask(
    _: *mut root::JS::JSMicroTask,
) -> *mut root::JSObject {
    let taken = current().tasks.taken.borrow();
    taken.as_ref().map_or(ptr::null_mut(), |job| from_object(job.realm.global()))
}

pub(crate) unsafe fn MaybeGetHostDefinedDataFromJSMicroTask(
    _: *mut root::JS::JSMicroTask,
    incumbentGlobal: root::JS::MutableHandleObject,
    optionalHostDefinedData: root::JS::MutableHandleObject,
) -> bool {
    let taken = current().tasks.taken.borrow();
    let Some(job) = taken.as_ref() else { return false };
    *incumbentGlobal.ptr = job.incumbent.to_object_or_null();
    *optionalHostDefinedData.ptr = job.data.to_object_or_null();
    true
}

pub(crate) unsafe fn MaybeGetPromiseFromJSMicroTask(
    _: *mut root::JS::JSMicroTask,
) -> *mut root::JSObject {
    // Asked for its user interaction state only, which is not kept.
    ptr::null_mut()
}

pub(crate) unsafe fn RunJSMicroTask(
    cx: *mut root::JSContext,
    _: root::JS::Handle<*mut root::JS::JSMicroTask>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let Some(job) = cx.tasks.taken.borrow_mut().take() else { return true };
    let alone = !job.is_at_home();
    let realm_ptr = Rc::as_ptr(&job.realm);
    // Sanderling: callers normally already entered `job.realm` via `AutoRealm` on
    // `execution_global`; skip `Rc::clone`, `cx.enter`, and `cx.leave` on that fast path while
    // keeping `job.realm` alive for `next_like`.
    let already_entered = cx.entered() == realm_ptr.cast_mut().cast();
    let _held = if already_entered {
        Some(job.realm)
    } else {
        cx.enter(job.realm);
        None
    };
    let mut r = cx.scope().run_job_safe(job.job);
    // What the embedder does around a job is the same for those of the same page that come right after it.
    while !alone && r.is_ok() {
        let Some(next) = cx.tasks.next_like(realm_ptr) else { break };
        r = cx.scope().run_job_safe(next.job);
    }
    let ok = cx.checked(r).is_some();
    if !already_entered {
        cx.leave();
    }
    ok
}

pub(crate) unsafe fn ClearKeptObjects(cx: *mut root::JSContext) {
    let mc = Cx::from_raw(cx).scope().mc;
    // Sanderling: iterate live realms in-place and skip realms whose `WeakState` was never
    // mutably borrowed (`WeakRef` construction/deref) since the last checkpoint, avoiding
    // `GcCell::borrow_mut` + `forget_kept` when zero kept objects exist.
    for_each_realm(|realm| unsafe {
        let weak = &(*realm).context().get().weak;
        if weak.was_written() {
            weak.borrow_mut(mc).forget_kept();
            weak.clear_written();
        }
    });
}

unsafe fn state(promise: HandleObject) -> f::Settled<'static> {
    let object = to_object(UnwrapObjectStatic(*promise.ptr));
    Scope::promise_state(object.into()).unwrap_or(f::Settled::Pending)
}

pub(crate) unsafe fn IsPromiseObject(obj: HandleObject) -> bool {
    Scope::is_promise(to_object(UnwrapObjectStatic(*obj.ptr)).into())
}

pub(crate) unsafe fn GetPromiseState(promise: HandleObject) -> root::JS::PromiseState {
    match state(promise) {
        f::Settled::Pending => root::JS::PromiseState::Pending,
        f::Settled::Fulfilled(_) => root::JS::PromiseState::Fulfilled,
        f::Settled::Rejected(_) => root::JS::PromiseState::Rejected,
    }
}

pub(crate) unsafe fn JS_GetPromiseResult(promise: HandleObject, dest: root::JS::MutableHandle<JSVal>) {
    *dest.ptr = match state(promise) {
        f::Settled::Pending => crate::sys::jsval::UndefinedValue(),
        f::Settled::Fulfilled(v) | f::Settled::Rejected(v) => from_value(v),
    };
}

pub(crate) unsafe fn GetPromiseIsHandled(promise: HandleObject) -> bool {
    matches!(to_object(*promise.ptr).get().borrow().kind, f::ObjectKind::Promise { handled: true, .. })
}

pub(crate) unsafe fn SetAnyPromiseIsHandled(cx: *mut root::JSContext, promise: HandleObject) -> bool {
    Cx::from_raw(cx).scope().set_promise_handled(to_object(*promise.ptr), true);
    true
}

pub(crate) unsafe fn GetPromiseUserInputEventHandlingState(
    _: *mut root::JSObject,
) -> root::JS::PromiseUserInputEventHandlingState {
    root::JS::PromiseUserInputEventHandlingState::DontCare
}

pub(crate) unsafe fn SetPromiseUserInputEventHandlingState(
    _: HandleObject,
    _: root::JS::PromiseUserInputEventHandlingState,
) -> bool {
    true
}

pub(crate) unsafe fn NewPromiseObject(
    cx: *mut root::JSContext,
    executor: HandleObject,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    if (*executor.ptr).is_null() {
        return from_object(a.new_promise());
    }
    let ctor = a.context.promise_ctor.into();
    let r = a.construct(ctor, &[to_object(*executor.ptr).into()], ctor);
    cx.checked(r).map_or(ptr::null_mut(), |v| from_value(v).to_object())
}

pub(crate) unsafe fn ResolvePromise(
    cx: *mut root::JSContext,
    promiseObj: HandleObject,
    resolutionValue: HandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    let promise = to_object(UnwrapObjectStatic(*promiseObj.ptr));
    let r = cx.scope().resolve_promise(promise, to_value(*resolutionValue.ptr));
    cx.checked(r).is_some()
}

pub(crate) unsafe fn RejectPromise(
    cx: *mut root::JSContext,
    promiseObj: HandleObject,
    rejectionValue: HandleValue,
) -> bool {
    let promise = to_object(UnwrapObjectStatic(*promiseObj.ptr));
    Cx::from_raw(cx).scope().reject_promise(promise, to_value(*rejectionValue.ptr));
    true
}

pub(crate) unsafe fn CallOriginalPromiseResolve(
    cx: *mut root::JSContext,
    resolutionValue: HandleValue,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().promise_resolve(to_value(*resolutionValue.ptr));
    cx.checked(r).map_or(ptr::null_mut(), from_object)
}

pub(crate) unsafe fn CallOriginalPromiseReject(
    cx: *mut root::JSContext,
    rejectionValue: HandleValue,
) -> *mut root::JSObject {
    let a = Cx::from_raw(cx).scope();
    let promise = a.new_promise();
    a.reject_promise(promise, to_value(*rejectionValue.ptr));
    from_object(promise)
}

pub(crate) unsafe fn AddPromiseReactions(
    cx: *mut root::JSContext,
    promise: HandleObject,
    onFulfilled: HandleObject,
    onRejected: HandleObject,
) -> bool {
    let cx = Cx::from_raw(cx);
    let promise = to_object(UnwrapObjectStatic(*promise.ptr));
    // The reaction is the promise's. It reaches the functions as they are: only the engine calls
    // them, so an embedder's wrappers would hide nothing.
    let react = |cx: &Cx| {
        let function = |h: HandleObject| match to_object_or_none(*h.ptr) {
            Some(o) if is_foreign(cx, o) => transparent(cx, o).into(),
            o => o.map_or(Value::Undefined, Value::Object),
        };
        let reaction = f::Reaction::Then {
            on_fulfilled: function(onFulfilled),
            on_rejected: function(onRejected),
            capability: None,
        };
        cx.scope().perform_then(promise, reaction);
    };
    if is_foreign(cx, promise) {
        let _held = cx.raw();
        let r = in_realm_of(cx, promise, |cx| Ok(react(cx)));
        return cx.checked(r).is_some();
    }
    react(cx);
    true
}
