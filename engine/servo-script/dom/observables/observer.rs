/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! What a subscription does with values, errors and its end: the "internal observers".

use std::cell::Cell;
use std::collections::VecDeque;
use std::mem;
use std::rc::Rc;

use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{BooleanValue, JSVal, UndefinedValue};
use js::rust::HandleValue;
use script_bindings::callback::{ExceptionHandling, TracedCallback};
use script_bindings::cell::DomRefCell;

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::codegen::Bindings::ObservableBinding::{
    CatchCallback, Mapper, ObservableInspectorAbortHandler, ObservableSubscriptionCallback,
    Predicate, Reducer, Visitor,
};
use crate::dom::bindings::codegen::Bindings::VoidFunctionBinding::VoidFunction;
use crate::dom::bindings::error::{Error, ErrorToJsval};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{AsHandleValue, Dom, MutNullableDom};
use crate::dom::observables::observable::Observable;
use crate::dom::observables::subscriber::Subscriber;
use crate::dom::promise::TracedPromise;
use crate::realms::enter_auto_realm;

/// <https://wicg.github.io/observable/#internal-observer>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Observer {
    steps: Steps,
    /// The signal that ends the subscription.
    signal: Option<Dom<AbortSignal>>,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum Steps {
    /// Callbacks of a page. Without `error`, errors are reported.
    Script {
        subscriber_global: Dom<crate::dom::globalscope::GlobalScope>,
        next: Option<TracedCallback<ObservableSubscriptionCallback>>,
        error: Option<TracedCallback<ObservableSubscriptionCallback>>,
        complete: Option<TracedCallback<VoidFunction>>,
    },
    /// The notifier of `takeUntil()`.
    Notifier(Dom<Subscriber>),
    /// Passes everything on.
    Forward(Dom<Subscriber>),
    Map {
        target: Dom<Subscriber>,
        mapper: TracedCallback<Mapper>,
        index: Cell<u64>,
    },
    Filter {
        target: Dom<Subscriber>,
        predicate: TracedCallback<Predicate>,
        index: Cell<u64>,
    },
    Take {
        target: Dom<Subscriber>,
        remaining: Cell<u64>,
    },
    Drop {
        target: Dom<Subscriber>,
        remaining: Cell<u64>,
    },
    FlatMap(#[ignore_malloc_size_of = "Rc"] Rc<FlatMap>),
    FlatMapInner(#[ignore_malloc_size_of = "Rc"] Rc<FlatMap>),
    SwitchMap(#[ignore_malloc_size_of = "Rc"] Rc<SwitchMap>),
    SwitchMapInner(#[ignore_malloc_size_of = "Rc"] Rc<SwitchMap>),
    Inspect {
        target: Dom<Subscriber>,
        inspector: Inspector,
    },
    Catch {
        target: Dom<Subscriber>,
        callback: TracedCallback<CatchCallback>,
    },
    /// The operators that return a promise.
    Promise {
        promise: TracedPromise,
        is_settled: Cell<bool>,
        index: Cell<u64>,
        collector: Collector,
    },
}

/// The callbacks of `inspect()`.
#[derive(Clone, Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Inspector {
    pub(crate) next: Option<TracedCallback<ObservableSubscriptionCallback>>,
    pub(crate) error: Option<TracedCallback<ObservableSubscriptionCallback>>,
    pub(crate) complete: Option<TracedCallback<VoidFunction>>,
    pub(crate) subscribe: Option<TracedCallback<VoidFunction>>,
    pub(crate) abort: Option<TracedCallback<ObservableInspectorAbortHandler>>,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum Collector {
    ToArray(#[ignore_malloc_size_of = "mozjs"] DomRefCell<Vec<Box<Heap<JSVal>>>>),
    ForEach(TracedCallback<Visitor>),
    Every(TracedCallback<Predicate>),
    First,
    Last(Slot),
    Find(TracedCallback<Predicate>),
    Some(TracedCallback<Predicate>),
    Reduce(TracedCallback<Reducer>, Slot),
}

/// A value that may not be there yet.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Slot {
    #[ignore_malloc_size_of = "mozjs"]
    value: Box<Heap<JSVal>>,
    is_set: Cell<bool>,
}

impl Slot {
    pub(crate) fn set(&self, value: HandleValue) {
        self.value.set(value.get());
        self.is_set.set(true);
    }
}

fn increment(index: &Cell<u64>) {
    index.set(index.get().wrapping_add(1));
}

impl Observer {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(steps: Steps, signal: Option<&AbortSignal>) -> Observer {
        Observer {
            steps,
            signal: signal.map(Dom::from_ref),
        }
    }

    pub(crate) fn signal(&self) -> Option<&AbortSignal> {
        self.signal.as_deref()
    }

    /// Whether the signal was made for this subscription only, so that no page knows it.
    pub(crate) fn owns_signal(&self) -> bool {
        match &self.steps {
            Steps::Promise { collector, .. } => {
                !matches!(collector, Collector::ToArray(_) | Collector::Last(_))
            },
            Steps::SwitchMapInner(_) => true,
            _ => false,
        }
    }

    pub(crate) fn next(&self, cx: &mut JSContext, value: HandleValue) {
        match &self.steps {
            Steps::Script { next, .. } => {
                if let Some(next) = next {
                    let _ = next.Call__(cx, value, ExceptionHandling::Report);
                }
            },
            Steps::Notifier(target) => target.complete(cx),
            Steps::Forward(target) => target.next(cx, value),
            Steps::Map {
                target,
                mapper,
                index,
            } => {
                rooted!(&in(cx) let mut mapped = UndefinedValue());
                if let Err(error) = mapper.Call__(
                    cx,
                    value,
                    index.get(),
                    mapped.handle_mut(),
                    ExceptionHandling::Rethrow,
                ) {
                    return target.fail(cx, error);
                }
                increment(index);
                target.next(cx, mapped.handle());
            },
            Steps::Filter {
                target,
                predicate,
                index,
            } => match predicate.Call__(cx, value, index.get(), ExceptionHandling::Rethrow) {
                Err(error) => target.fail(cx, error),
                Ok(matches) => {
                    increment(index);
                    if matches {
                        target.next(cx, value);
                    }
                },
            },
            Steps::Take { target, remaining } => {
                target.next(cx, value);
                // The value may have led to others, and to the end.
                remaining.set(remaining.get().saturating_sub(1));
                if remaining.get() == 0 {
                    target.complete(cx);
                }
            },
            Steps::Drop { target, remaining } => {
                if remaining.get() > 0 {
                    remaining.set(remaining.get() - 1);
                } else {
                    target.next(cx, value);
                }
            },
            Steps::FlatMap(state) => state.next(cx, value),
            Steps::FlatMapInner(state) => state.target.next(cx, value),
            Steps::SwitchMap(state) => state.next(cx, value),
            Steps::SwitchMapInner(state) => state.target.next(cx, value),
            Steps::Inspect { target, inspector } => {
                if let Some(next) = &inspector.next &&
                    let Err(error) = next.Call__(cx, value, ExceptionHandling::Rethrow)
                {
                    rooted!(&in(cx) let mut exception = UndefinedValue());
                    error.to_jsval(cx, &target.global(), exception.handle_mut());
                    remove_inspector(target);
                    return target.error(cx, exception.handle());
                }
                target.next(cx, value);
            },
            Steps::Catch { target, .. } => target.next(cx, value),
            Steps::Promise {
                index, collector, ..
            } => self.collect(cx, collector, index, value),
        }
    }

    pub(crate) fn error(&self, cx: &mut JSContext, error: HandleValue) {
        match &self.steps {
            Steps::Script {
                subscriber_global,
                error: callback,
                ..
            } => match callback {
                Some(callback) => {
                    let _ = callback.Call__(cx, error, ExceptionHandling::Report);
                },
                None => subscriber_global.report_an_exception(cx, error),
            },
            Steps::Notifier(target) => target.complete(cx),
            Steps::Forward(target) |
            Steps::Map { target, .. } |
            Steps::Filter { target, .. } |
            Steps::Take { target, .. } |
            Steps::Drop { target, .. } => target.error(cx, error),
            Steps::FlatMap(state) | Steps::FlatMapInner(state) => state.target.error(cx, error),
            Steps::SwitchMap(state) | Steps::SwitchMapInner(state) => state.target.error(cx, error),
            Steps::Inspect { target, inspector } => {
                remove_inspector(target);
                if let Some(callback) = &inspector.error &&
                    let Err(error) = callback.Call__(cx, error, ExceptionHandling::Rethrow)
                {
                    return target.fail(cx, error);
                }
                target.error(cx, error);
            },
            Steps::Catch { target, callback } => {
                rooted!(&in(cx) let mut result = UndefinedValue());
                let inner = callback
                    .Call__(cx, error, result.handle_mut(), ExceptionHandling::Rethrow)
                    .and_then(|()| Observable::convert(cx, &target.global(), result.handle()));
                match inner {
                    Ok(inner) => inner.subscribe_for(cx, target, Steps::Forward(target.clone())),
                    Err(error) => target.fail(cx, error),
                }
            },
            Steps::Promise { .. } => self.reject(cx, error),
        }
    }

    pub(crate) fn complete(&self, cx: &mut JSContext) {
        match &self.steps {
            Steps::Script { complete, .. } => {
                if let Some(complete) = complete {
                    let _ = complete.Call__(cx, ExceptionHandling::Report);
                }
            },
            Steps::Notifier(_) => {},
            Steps::Forward(target) |
            Steps::Map { target, .. } |
            Steps::Filter { target, .. } |
            Steps::Take { target, .. } |
            Steps::Drop { target, .. } |
            Steps::Catch { target, .. } => target.complete(cx),
            Steps::FlatMap(state) => {
                state.is_outer_done.set(true);
                if !state.is_active.get() {
                    state.target.complete(cx);
                }
            },
            Steps::FlatMapInner(state) => state.inner_complete(cx),
            Steps::SwitchMap(state) => {
                state.is_outer_done.set(true);
                if state.inner_signal.get().is_none() {
                    state.target.complete(cx);
                }
            },
            Steps::SwitchMapInner(state) => {
                if state.is_outer_done.get() {
                    state.target.complete(cx);
                } else {
                    state.inner_signal.set(None);
                }
            },
            Steps::Inspect { target, inspector } => {
                remove_inspector(target);
                if let Some(callback) = &inspector.complete &&
                    let Err(error) = callback.Call__(cx, ExceptionHandling::Rethrow)
                {
                    return target.fail(cx, error);
                }
                target.complete(cx);
            },
            Steps::Promise { collector, .. } => self.finish(cx, collector),
        }
    }

    /// The signal was aborted.
    pub(crate) fn aborted(&self, cx: &mut JSContext, reason: HandleValue) {
        if let Steps::Promise { .. } = &self.steps {
            self.reject(cx, reason);
        }
    }

    /// The next steps of the operators that return a promise.
    fn collect(
        &self,
        cx: &mut JSContext,
        collector: &Collector,
        index: &Cell<u64>,
        value: HandleValue,
    ) {
        let at = index.get();
        let result = match collector {
            Collector::ToArray(values) => {
                values.borrow_mut().push(Heap::boxed(value.get()));
                return;
            },
            Collector::First => {
                self.resolve(cx, value);
                return self.abort(cx, HandleValue::undefined());
            },
            Collector::Last(slot) => return slot.set(value),
            Collector::ForEach(visitor) => visitor
                .Call__(cx, value, at, ExceptionHandling::Rethrow)
                .map(|()| None),
            Collector::Every(predicate) => predicate
                .Call__(cx, value, at, ExceptionHandling::Rethrow)
                .map(|passed| (!passed).then_some(BooleanValue(false))),
            Collector::Find(predicate) => predicate
                .Call__(cx, value, at, ExceptionHandling::Rethrow)
                .map(|passed| passed.then(|| value.get())),
            Collector::Some(predicate) => predicate
                .Call__(cx, value, at, ExceptionHandling::Rethrow)
                .map(|passed| passed.then_some(BooleanValue(true))),
            Collector::Reduce(reducer, slot) => {
                if !slot.is_set.get() {
                    slot.set(value);
                    return increment(index);
                }
                rooted!(&in(cx) let accumulator = slot.value.get());
                rooted!(&in(cx) let mut reduced = UndefinedValue());
                reducer
                    .Call__(
                        cx,
                        accumulator.handle(),
                        value,
                        at,
                        reduced.handle_mut(),
                        ExceptionHandling::Rethrow,
                    )
                    .map(|()| {
                        slot.set(reduced.handle());
                        None
                    })
            },
        };
        match result {
            Err(error) => {
                rooted!(&in(cx) let mut exception = UndefinedValue());
                if let Some(signal) = &self.signal {
                    error.to_jsval(cx, &signal.global(), exception.handle_mut());
                }
                self.reject(cx, exception.handle());
                self.abort(cx, exception.handle());
            },
            Ok(answer) => {
                increment(index);
                if let Some(answer) = answer {
                    rooted!(&in(cx) let answer = answer);
                    self.resolve(cx, answer.handle());
                    self.abort(cx, HandleValue::undefined());
                }
            },
        }
    }

    /// The complete steps of the operators that return a promise.
    fn finish(&self, cx: &mut JSContext, collector: &Collector) {
        match collector {
            Collector::ToArray(values) => {
                rooted_vec!(let values <- mem::take(&mut *values.borrow_mut()).into_iter());
                if let Some(promise) = self.settle() {
                    let values: Vec<HandleValue> =
                        values.iter().map(|value| value.as_handle_value()).collect();
                    promise.root(cx).resolve_native(cx, &values);
                }
            },
            Collector::ForEach(_) | Collector::Find(_) => {
                self.resolve(cx, HandleValue::undefined())
            },
            Collector::Every(_) | Collector::Some(_) => {
                let answer = matches!(collector, Collector::Every(_));
                rooted!(&in(cx) let answer = BooleanValue(answer));
                self.resolve(cx, answer.handle());
            },
            Collector::Last(slot) | Collector::Reduce(_, slot) if slot.is_set.get() => {
                rooted!(&in(cx) let value = slot.value.get());
                self.resolve(cx, value.handle());
            },
            Collector::First | Collector::Last(_) => {
                self.reject_error(cx, Error::Range(c"The Observable has no values".to_owned()))
            },
            Collector::Reduce(..) => self.reject_error(
                cx,
                Error::Type(
                    c"The Observable has no values, and there is no initial value".to_owned(),
                ),
            ),
        }
    }

    /// The promise, the first time only.
    fn settle(&self) -> Option<&TracedPromise> {
        match &self.steps {
            Steps::Promise {
                promise,
                is_settled,
                ..
            } => (!is_settled.replace(true)).then_some(promise),
            _ => None,
        }
    }

    fn resolve(&self, cx: &mut JSContext, value: HandleValue) {
        if let Some(promise) = self.settle() {
            let promise = promise.root(cx);
            let mut realm = enter_auto_realm(cx, &*promise);
            promise.resolve(&mut realm, value);
        }
    }

    fn reject(&self, cx: &mut JSContext, reason: HandleValue) {
        if let Some(promise) = self.settle() {
            let promise = promise.root(cx);
            let mut realm = enter_auto_realm(cx, &*promise);
            promise.reject(&mut realm, reason);
        }
    }

    fn reject_error(&self, cx: &mut JSContext, error: Error) {
        if let Some(promise) = self.settle() {
            promise.root(cx).reject_error(cx, error);
        }
    }

    fn abort(&self, cx: &mut JSContext, reason: HandleValue) {
        if let Some(signal) = &self.signal {
            let mut realm = enter_auto_realm(cx, &**signal);
            signal.signal_abort(&mut realm.current_realm(), reason);
        }
    }
}

/// The abort callback of `inspect()` is not for subscriptions that the producer ends.
fn remove_inspector(target: &Subscriber) {
    target
        .signal()
        .remove_algorithms(|algorithm| matches!(algorithm, AbortAlgorithm::InspectObservable(_)));
}

/// The state that the outer and the inner observers of `flatMap()` share.
#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct FlatMap {
    target: Dom<Subscriber>,
    mapper: TracedCallback<Mapper>,
    index: Cell<u64>,
    queue: DomRefCell<VecDeque<Box<Heap<JSVal>>>>,
    /// Whether there is an inner subscription.
    is_active: Cell<bool>,
    is_outer_done: Cell<bool>,
    /// Inner observables can complete while they are subscribed to. Then the loop in `run` goes
    /// on, as calls inside each other would need a deep stack for a long queue.
    is_subscribing: Cell<bool>,
    is_inner_done: Cell<bool>,
}

impl FlatMap {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(target: &Subscriber, mapper: &TracedCallback<Mapper>) -> Rc<FlatMap> {
        Rc::new(FlatMap {
            target: Dom::from_ref(target),
            mapper: mapper.clone(),
            index: Cell::new(0),
            queue: Default::default(),
            is_active: Cell::new(false),
            is_outer_done: Cell::new(false),
            is_subscribing: Cell::new(false),
            is_inner_done: Cell::new(false),
        })
    }

    fn next(self: &Rc<Self>, cx: &mut JSContext, value: HandleValue) {
        if self.is_active.get() {
            self.queue.borrow_mut().push_back(Heap::boxed(value.get()));
            return;
        }
        self.is_active.set(true);
        self.run(cx, value);
    }

    fn inner_complete(self: &Rc<Self>, cx: &mut JSContext) {
        if self.is_subscribing.get() {
            self.is_inner_done.set(true);
            return;
        }
        rooted!(&in(cx) let mut value = UndefinedValue());
        if let Some(next) = self.take_next() {
            value.set(next);
            self.run(cx, value.handle());
        } else {
            self.finish(cx);
        }
    }

    fn take_next(&self) -> Option<JSVal> {
        Some(self.queue.borrow_mut().pop_front()?.get())
    }

    fn finish(&self, cx: &mut JSContext) {
        self.is_active.set(false);
        if self.is_outer_done.get() {
            self.target.complete(cx);
        }
    }

    /// <https://wicg.github.io/observable/#flatmap-process-next-value-steps>
    fn run(self: &Rc<Self>, cx: &mut JSContext, value: HandleValue) {
        rooted!(&in(cx) let mut value = value.get());
        loop {
            let inner = match map_to_observable(
                cx,
                &self.target,
                &self.mapper,
                &self.index,
                value.handle(),
            ) {
                Ok(inner) => inner,
                Err(error) => return self.target.fail(cx, error),
            };
            self.is_inner_done.set(false);
            self.is_subscribing.set(true);
            inner.subscribe_for(cx, &self.target, Steps::FlatMapInner(self.clone()));
            self.is_subscribing.set(false);
            if !self.is_inner_done.get() {
                return;
            }
            match self.take_next() {
                Some(next) => value.set(next),
                None => return self.finish(cx),
            }
        }
    }
}

fn map_to_observable(
    cx: &mut JSContext,
    target: &Subscriber,
    mapper: &TracedCallback<Mapper>,
    index: &Cell<u64>,
    value: HandleValue,
) -> Result<crate::dom::bindings::root::DomRoot<Observable>, Error> {
    rooted!(&in(cx) let mut mapped = UndefinedValue());
    mapper.Call__(
        cx,
        value,
        index.get(),
        mapped.handle_mut(),
        ExceptionHandling::Rethrow,
    )?;
    increment(index);
    Observable::convert(cx, &target.global(), mapped.handle())
}

/// The state that the outer and the inner observers of `switchMap()` share.
#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct SwitchMap {
    target: Dom<Subscriber>,
    mapper: TracedCallback<Mapper>,
    index: Cell<u64>,
    is_outer_done: Cell<bool>,
    /// The signal of the inner subscription, if there is one.
    inner_signal: MutNullableDom<AbortSignal>,
}

impl SwitchMap {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(target: &Subscriber, mapper: &TracedCallback<Mapper>) -> Rc<SwitchMap> {
        Rc::new(SwitchMap {
            target: Dom::from_ref(target),
            mapper: mapper.clone(),
            index: Cell::new(0),
            is_outer_done: Cell::new(false),
            inner_signal: Default::default(),
        })
    }

    fn next(self: &Rc<Self>, cx: &mut JSContext, value: HandleValue) {
        if let Some(signal) = self.inner_signal.get() {
            let mut realm = enter_auto_realm(cx, &*signal);
            signal.signal_abort(&mut realm.current_realm(), HandleValue::undefined());
            signal.detach();
        }
        let signal = AbortSignal::new_following(cx, self.target.signal());
        self.inner_signal.set(Some(&signal));
        // <https://wicg.github.io/observable/#switchmap-process-next-value-steps>
        match map_to_observable(cx, &self.target, &self.mapper, &self.index, value) {
            Ok(inner) => {
                inner.subscribe_with(cx, Steps::SwitchMapInner(self.clone()), Some(&signal))
            },
            Err(error) => self.target.fail(cx, error),
        }
    }
}
