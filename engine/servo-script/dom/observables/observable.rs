/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::ptr;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::{
    CallArgs, GetFunctionNativeReserved, Heap, JS_GetFunctionObject, JSContext as RawJSContext,
    JSObject, SetFunctionNativeReserved, SymbolCode,
};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::wrappers2::{IsPromiseObject, NewFunctionWithReserved};
use js::rust::{HandleObject, HandleValue};
use script_bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use script_bindings::conversions::root_from_handlevalue;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{
    DomObject, Reflector, reflect_dom_object, reflect_dom_object_with_proto,
};
use script_bindings::trace::RootedTraceableBox;

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::codegen::Bindings::AbortSignalBinding::AbortSignalMethods;
use crate::dom::bindings::codegen::Bindings::EventListenerBinding::EventListener;
use crate::dom::bindings::codegen::Bindings::EventTargetBinding::{
    AddEventListenerOptions, EventListenerOptions,
};
use crate::dom::bindings::codegen::Bindings::ObservableBinding::{
    CatchCallback, Mapper, ObservableEventListenerOptions, ObservableMethods, Predicate, Reducer,
    SubscribeCallback, SubscribeOptions, Visitor,
};
use crate::dom::bindings::codegen::Bindings::VoidFunctionBinding::VoidFunction;
use crate::dom::bindings::codegen::UnionTypes::{
    ObservableSubscriptionCallbackOrObservableInspector,
    ObservableSubscriptionCallbackOrSubscriptionObserver,
};
use crate::dom::bindings::error::{Error, ErrorToJsval, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::weakref::MutableWeakRef;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::observables::iterable::{
    PromiseReaction, get_symbol_method, subscribe_to_async_iterable, subscribe_to_iterable,
};
use crate::dom::observables::observer::{
    Collector, FlatMap, Inspector, Observer, Steps, SwitchMap,
};
use crate::dom::observables::subscriber::may_run;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::PromiseNativeHandler;
use crate::dom::subscriber::Subscriber;
use crate::realms::enter_auto_realm;

/// What an observable does with a new subscriber: the "subscribe callback".
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Source {
    Callback(TracedCallback<SubscribeCallback>),
    Iterable(#[ignore_malloc_size_of = "mozjs"] Box<Heap<JSVal>>),
    AsyncIterable(#[ignore_malloc_size_of = "mozjs"] Box<Heap<JSVal>>),
    Promise(TracedPromise),
    /// <https://wicg.github.io/observable/#dom-eventtarget-when>
    Events {
        target: Dom<EventTarget>,
        ty: TracedDOMString,
        capture: bool,
        passive: Option<bool>,
    },
    Operator(Dom<Observable>, Operator),
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Operator {
    TakeUntil(Dom<Observable>),
    Map(TracedCallback<Mapper>),
    Filter(TracedCallback<Predicate>),
    Take(u64),
    Drop(u64),
    FlatMap(TracedCallback<Mapper>),
    SwitchMap(TracedCallback<Mapper>),
    Inspect(Inspector),
    Catch(TracedCallback<CatchCallback>),
    Finally(TracedCallback<VoidFunction>),
}

/// <https://wicg.github.io/observable/#observable>
#[dom_struct]
pub(crate) struct Observable {
    reflector: Reflector,
    source: Source,
    weak_subscriber: MutableWeakRef<Subscriber>,
}

impl Observable {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_inherited(source: Source) -> Observable {
        Observable {
            reflector: Reflector::new(),
            source,
            weak_subscriber: MutableWeakRef::new(None),
        }
    }

    /// The caller has to root what is in `source` meanwhile.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new(cx: &mut JSContext, global: &GlobalScope, source: Source) -> DomRoot<Observable> {
        reflect_dom_object(cx, Box::new(Self::new_inherited(source)), global)
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn derive(&self, cx: &mut JSContext, operator: Operator) -> DomRoot<Observable> {
        let source = Source::Operator(Dom::from_ref(self), operator);
        Self::new(cx, &self.global(), source)
    }

    /// <https://wicg.github.io/observable/#dom-eventtarget-when>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn from_events(
        cx: &mut JSContext,
        target: &EventTarget,
        ty: DOMString,
        options: &ObservableEventListenerOptions,
    ) -> DomRoot<Observable> {
        let source = Source::Events {
            target: Dom::from_ref(target),
            ty: ty.traced(),
            capture: options.capture,
            passive: options.passive,
        };
        Self::new(cx, &target.global(), source)
    }

    /// <https://wicg.github.io/observable/#convert-to-an-observable>
    #[expect(unsafe_code)]
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn convert(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: HandleValue,
    ) -> Fallible<DomRoot<Observable>> {
        if value.is_object() {
            if let Ok(observable) = root_from_handlevalue::<Observable>(cx, value) {
                return Ok(observable);
            }
            rooted!(&in(cx) let mut method = UndefinedValue());
            if get_symbol_method(cx, value, SymbolCode::asyncIterator, method.handle_mut())? {
                let source = Source::AsyncIterable(Heap::boxed(value.get()));
                return Ok(Self::new(cx, global, source));
            }
            if get_symbol_method(cx, value, SymbolCode::iterator, method.handle_mut())? {
                let source = Source::Iterable(Heap::boxed(value.get()));
                return Ok(Self::new(cx, global, source));
            }
            rooted!(&in(cx) let object = value.to_object());
            // SAFETY: The value is an object, and rooted.
            if unsafe { IsPromiseObject(object.handle()) } {
                let promise = Promise::new_with_js_promise(cx, object.handle());
                return Ok(Self::new(cx, global, Source::Promise(promise.to_traced())));
            }
        }
        Err(Error::Type(
            c"The value is not an Observable, async iterable, iterable or Promise".to_owned(),
        ))
    }

    /// Subscribes on behalf of `target`, whose signal ends this subscription.
    pub(crate) fn subscribe_for(&self, cx: &mut JSContext, target: &Subscriber, steps: Steps) {
        self.subscribe_with(cx, steps, Some(target.signal()));
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn subscribe_with(
        &self,
        cx: &mut JSContext,
        steps: Steps,
        signal: Option<&AbortSignal>,
    ) {
        // Nothing can be collected until the steps are in this box.
        let observer = RootedTraceableBox::new(Rc::new(Observer::new(steps, signal)));
        self.subscribe(cx, &observer);
    }

    /// <https://wicg.github.io/observable/#subscribe-to-an-observable>
    fn subscribe(&self, cx: &mut JSContext, observer: &Rc<Observer>) {
        let global = self.global();
        if !may_run(&global) {
            return;
        }
        // Chains of native operators subscribe without JavaScript in between.
        if !js::rust::has_native_stack(cx) {
            rooted!(&in(cx) let mut error = UndefinedValue());
            Error::Range(c"Maximum call stack size exceeded".to_owned()).to_jsval(
                cx,
                &global,
                error.handle_mut(),
            );
            return observer.error(cx, error.handle());
        }

        let active = self
            .weak_subscriber
            .root()
            .filter(|subscriber| subscriber.is_active());
        let signal = observer.signal();
        if let Some(subscriber) = active {
            if signal.is_none_or(|signal| !signal.aborted()) {
                subscriber.add_observer(observer);
                Self::end_with_signal(&subscriber, observer);
            }
            return;
        }

        let subscriber = Subscriber::new(cx, &global);
        subscriber.add_observer(observer);
        self.weak_subscriber.set(Some(&subscriber));
        match signal {
            Some(signal) if signal.aborted() => {
                rooted!(&in(cx) let mut reason = UndefinedValue());
                signal.Reason(reason.handle_mut());
                subscriber.close(cx, reason.handle());
            },
            _ => Self::end_with_signal(&subscriber, observer),
        }
        self.run_source(cx, &subscriber);
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn end_with_signal(subscriber: &Subscriber, observer: &Rc<Observer>) {
        if let Some(signal) = observer.signal() {
            signal.add(&AbortAlgorithm::Unsubscribe(
                Dom::from_ref(subscriber),
                observer.clone(),
            ));
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn run_source(&self, cx: &mut JSContext, subscriber: &Subscriber) {
        match &self.source {
            Source::Callback(callback) => {
                if let Err(error) = callback.Call__(cx, subscriber, ExceptionHandling::Rethrow) {
                    subscriber.fail(cx, error);
                }
            },
            Source::Iterable(value) => {
                rooted!(&in(cx) let value = value.get());
                subscribe_to_iterable(cx, subscriber, value.handle());
            },
            Source::AsyncIterable(value) => {
                rooted!(&in(cx) let value = value.get());
                subscribe_to_async_iterable(cx, subscriber, value.handle());
            },
            Source::Promise(promise) => {
                let global = self.global();
                let handler = PromiseNativeHandler::new(
                    cx,
                    &global,
                    Some(Box::new(PromiseReaction::Fulfilled(Dom::from_ref(
                        subscriber,
                    )))),
                    Some(Box::new(PromiseReaction::Rejected(Dom::from_ref(
                        subscriber,
                    )))),
                );
                let mut realm = enter_auto_realm(cx, &*global);
                let cx = &mut realm.current_realm();
                promise.root(cx).append_native_handler(cx, &handler);
            },
            Source::Events {
                target,
                ty,
                capture,
                passive,
            } => {
                if subscriber.signal().aborted() {
                    return;
                }
                let listener = create_event_listener(cx, subscriber);
                target.add_event_listener(
                    ty.clone().root(),
                    Some(listener),
                    &AddEventListenerOptions {
                        parent: EventListenerOptions { capture: *capture },
                        once: false,
                        passive: *passive,
                        signal: Some(Dom::from_ref(subscriber.signal())),
                    },
                );
            },
            Source::Operator(source, operator) => operator.start(cx, source, subscriber),
        }
    }

    /// Subscribes for an operator that returns a promise. `owns_signal` is for those that can end
    /// the subscription themselves.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn collect(
        &self,
        cx: &mut JSContext,
        collector: Collector,
        options: &SubscribeOptions,
        owns_signal: bool,
    ) -> RootedPromise {
        let collector = RootedTraceableBox::new(collector);
        let global = self.global();
        let promise = {
            let mut realm = enter_auto_realm(cx, &*global);
            Promise::new_in_realm(&mut realm.current_realm())
        };
        let signal = options.signal.as_ref().map(|signal| signal.as_rooted());
        let signal = if owns_signal {
            Some(match signal {
                Some(signal) => {
                    AbortSignal::create_dependent_abort_signal(cx, vec![signal], &global)
                },
                None => AbortSignal::new_with_proto(cx, &global, None),
            })
        } else {
            signal
        };
        if let Some(signal) = &signal &&
            signal.aborted()
        {
            rooted!(&in(cx) let mut reason = UndefinedValue());
            signal.Reason(reason.handle_mut());
            promise.reject(cx, reason.handle());
            return promise;
        }
        let steps = Steps::Promise {
            promise: promise.to_traced(),
            is_settled: Default::default(),
            index: Default::default(),
            collector: collector.into_inner(),
        };
        self.subscribe_with(cx, steps, signal.as_deref());
        promise
    }
}

impl Operator {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn start(&self, cx: &mut JSContext, source: &Observable, subscriber: &Subscriber) {
        let target = Dom::from_ref(subscriber);
        let steps = match self {
            Operator::TakeUntil(notifier) => {
                notifier.subscribe_for(cx, subscriber, Steps::Notifier(target.clone()));
                if !subscriber.is_active() {
                    return;
                }
                Steps::Forward(target)
            },
            Operator::Map(mapper) => Steps::Map {
                target,
                mapper: mapper.clone(),
                index: Default::default(),
            },
            Operator::Filter(predicate) => Steps::Filter {
                target,
                predicate: predicate.clone(),
                index: Default::default(),
            },
            Operator::Take(0) => return subscriber.complete(cx),
            Operator::Take(amount) => Steps::Take {
                target,
                remaining: (*amount).into(),
            },
            Operator::Drop(amount) => Steps::Drop {
                target,
                remaining: (*amount).into(),
            },
            Operator::FlatMap(mapper) => Steps::FlatMap(FlatMap::new(subscriber, mapper)),
            Operator::SwitchMap(mapper) => Steps::SwitchMap(SwitchMap::new(subscriber, mapper)),
            Operator::Inspect(inspector) => {
                if let Some(callback) = &inspector.subscribe &&
                    let Err(error) = callback.Call__(cx, ExceptionHandling::Rethrow)
                {
                    return subscriber.fail(cx, error);
                }
                if let Some(callback) = &inspector.abort {
                    subscriber
                        .signal()
                        .add(&AbortAlgorithm::InspectObservable(callback.clone()));
                }
                Steps::Inspect {
                    target,
                    inspector: inspector.clone(),
                }
            },
            Operator::Catch(callback) => Steps::Catch {
                target,
                callback: callback.clone(),
            },
            Operator::Finally(callback) => {
                subscriber.add_teardown(cx, callback);
                Steps::Forward(target)
            },
        };
        source.subscribe_for(cx, subscriber, steps);
    }
}

const SLOT_SUBSCRIBER: usize = 0;

/// <https://wicg.github.io/observable/#observable-event-listener-invoke-algorithm>
#[expect(unsafe_code)]
unsafe extern "C" fn event_callback(cx: *mut RawJSContext, argc: u32, vp: *mut JSVal) -> bool {
    // SAFETY: it is safe to construct a JSContext from engine hook.
    let mut cx = unsafe { JSContext::from_ptr(ptr::NonNull::new(cx).unwrap()) };
    let mut cx = CurrentRealm::assert(&mut cx);
    let cx = &mut cx;
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    rooted!(&in(cx) let subscriber =
        unsafe { *GetFunctionNativeReserved(args.callee(), SLOT_SUBSCRIBER) });
    if let Ok(subscriber) = root_from_handlevalue::<Subscriber>(cx, subscriber.handle()) {
        subscriber.next(cx, unsafe { HandleValue::from_raw(args.get(0)) });
    }
    // This is where the callee was.
    args.rval().set(UndefinedValue());
    true
}

/// A listener for an event target that gives its events to `subscriber`, which it keeps alive.
/// Like the callbacks of pages, it remembers the global that subscribes.
#[expect(unsafe_code)]
fn create_event_listener(
    cx: &mut JSContext,
    subscriber: &Subscriber,
) -> RootedCallback<EventListener> {
    let global = subscriber.global();
    let mut realm = enter_auto_realm(cx, &*global);
    let cx = &mut realm.current_realm();
    // SAFETY: The function has two slots for values, and is rooted until the callback roots it.
    unsafe {
        let function = NewFunctionWithReserved(cx, Some(event_callback), 1, 0, ptr::null());
        assert!(!function.is_null());
        rooted!(&in(cx) let function: *mut JSObject = JS_GetFunctionObject(function));
        SetFunctionNativeReserved(
            function.get(),
            SLOT_SUBSCRIBER,
            &ObjectValue(*subscriber.reflector().get_jsobject()),
        );
        EventListener::new(cx, function.get())
    }
}

impl ObservableMethods<crate::DomTypeHolder> for Observable {
    /// <https://wicg.github.io/observable/#dom-observable-observable>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        callback: RootedCallback<SubscribeCallback>,
    ) -> DomRoot<Observable> {
        let source = Source::Callback(callback.to_traced());
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited(source)), global, proto)
    }

    /// <https://wicg.github.io/observable/#dom-observable-subscribe>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn Subscribe(
        &self,
        cx: &mut JSContext,
        observer: ObservableSubscriptionCallbackOrSubscriptionObserver,
        options: &SubscribeOptions,
    ) {
        let subscriber_global = Dom::from_ref(&*self.global());
        let steps = match &observer {
            ObservableSubscriptionCallbackOrSubscriptionObserver::ObservableSubscriptionCallback(
                next,
            ) => Steps::Script {
                subscriber_global,
                next: Some(next.to_traced()),
                error: None,
                complete: None,
            },
            ObservableSubscriptionCallbackOrSubscriptionObserver::SubscriptionObserver(
                observer,
            ) => Steps::Script {
                subscriber_global,
                next: observer.next.clone(),
                error: observer.error.clone(),
                complete: observer.complete.clone(),
            },
        };
        self.subscribe_with(cx, steps, options.signal.as_deref());
    }

    /// <https://wicg.github.io/observable/#dom-observable-from>
    fn From(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: HandleValue,
    ) -> Fallible<DomRoot<Observable>> {
        Self::convert(cx, global, value)
    }

    /// <https://wicg.github.io/observable/#dom-observable-takeuntil>
    fn TakeUntil(&self, cx: &mut JSContext, value: HandleValue) -> Fallible<DomRoot<Observable>> {
        let notifier = Self::convert(cx, &self.global(), value)?;
        Ok(self.derive(cx, Operator::TakeUntil(Dom::from_ref(&*notifier))))
    }

    /// <https://wicg.github.io/observable/#dom-observable-map>
    fn Map(&self, cx: &mut JSContext, mapper: RootedCallback<Mapper>) -> DomRoot<Observable> {
        self.derive(cx, Operator::Map(mapper.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-filter>
    fn Filter(
        &self,
        cx: &mut JSContext,
        predicate: RootedCallback<Predicate>,
    ) -> DomRoot<Observable> {
        self.derive(cx, Operator::Filter(predicate.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-take>
    fn Take(&self, cx: &mut JSContext, amount: u64) -> DomRoot<Observable> {
        self.derive(cx, Operator::Take(amount))
    }

    /// <https://wicg.github.io/observable/#dom-observable-drop>
    fn Drop(&self, cx: &mut JSContext, amount: u64) -> DomRoot<Observable> {
        self.derive(cx, Operator::Drop(amount))
    }

    /// <https://wicg.github.io/observable/#dom-observable-flatmap>
    fn FlatMap(&self, cx: &mut JSContext, mapper: RootedCallback<Mapper>) -> DomRoot<Observable> {
        self.derive(cx, Operator::FlatMap(mapper.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-switchmap>
    fn SwitchMap(&self, cx: &mut JSContext, mapper: RootedCallback<Mapper>) -> DomRoot<Observable> {
        self.derive(cx, Operator::SwitchMap(mapper.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-inspect>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn Inspect(
        &self,
        cx: &mut JSContext,
        inspector: ObservableSubscriptionCallbackOrObservableInspector,
    ) -> DomRoot<Observable> {
        let callbacks = match &inspector {
            ObservableSubscriptionCallbackOrObservableInspector::ObservableSubscriptionCallback(
                next,
            ) => Inspector {
                next: Some(next.to_traced()),
                ..Default::default()
            },
            ObservableSubscriptionCallbackOrObservableInspector::ObservableInspector(inspector) => {
                Inspector {
                    next: inspector.next.clone(),
                    error: inspector.error.clone(),
                    complete: inspector.complete.clone(),
                    subscribe: inspector.subscribe.clone(),
                    abort: inspector.abort.clone(),
                }
            },
        };
        self.derive(cx, Operator::Inspect(callbacks))
    }

    /// <https://wicg.github.io/observable/#dom-observable-catch>
    fn Catch(
        &self,
        cx: &mut JSContext,
        callback: RootedCallback<CatchCallback>,
    ) -> DomRoot<Observable> {
        self.derive(cx, Operator::Catch(callback.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-finally>
    fn Finally(
        &self,
        cx: &mut JSContext,
        callback: RootedCallback<VoidFunction>,
    ) -> DomRoot<Observable> {
        self.derive(cx, Operator::Finally(callback.to_traced()))
    }

    /// <https://wicg.github.io/observable/#dom-observable-toarray>
    fn ToArray(&self, cx: &mut JSContext, options: &SubscribeOptions) -> RootedPromise {
        self.collect(cx, Collector::ToArray(Default::default()), options, false)
    }

    /// <https://wicg.github.io/observable/#dom-observable-foreach>
    fn ForEach(
        &self,
        cx: &mut JSContext,
        callback: RootedCallback<Visitor>,
        options: &SubscribeOptions,
    ) -> RootedPromise {
        self.collect(cx, Collector::ForEach(callback.to_traced()), options, true)
    }

    /// <https://wicg.github.io/observable/#dom-observable-every>
    fn Every(
        &self,
        cx: &mut JSContext,
        predicate: RootedCallback<Predicate>,
        options: &SubscribeOptions,
    ) -> RootedPromise {
        self.collect(cx, Collector::Every(predicate.to_traced()), options, true)
    }

    /// <https://wicg.github.io/observable/#dom-observable-first>
    fn First(&self, cx: &mut JSContext, options: &SubscribeOptions) -> RootedPromise {
        self.collect(cx, Collector::First, options, true)
    }

    /// <https://wicg.github.io/observable/#dom-observable-last>
    fn Last(&self, cx: &mut JSContext, options: &SubscribeOptions) -> RootedPromise {
        self.collect(cx, Collector::Last(Default::default()), options, false)
    }

    /// <https://wicg.github.io/observable/#dom-observable-find>
    fn Find(
        &self,
        cx: &mut JSContext,
        predicate: RootedCallback<Predicate>,
        options: &SubscribeOptions,
    ) -> RootedPromise {
        self.collect(cx, Collector::Find(predicate.to_traced()), options, true)
    }

    /// <https://wicg.github.io/observable/#dom-observable-some>
    fn Some(
        &self,
        cx: &mut JSContext,
        predicate: RootedCallback<Predicate>,
        options: &SubscribeOptions,
    ) -> RootedPromise {
        self.collect(cx, Collector::Some(predicate.to_traced()), options, true)
    }

    /// <https://wicg.github.io/observable/#dom-observable-reduce>
    fn Reduce(
        &self,
        cx: &mut JSContext,
        reducer: RootedCallback<Reducer>,
        initial_value: HandleValue,
        options: &SubscribeOptions,
    ) -> RootedPromise {
        let collector = Collector::Reduce(reducer.to_traced(), Default::default());
        if let Collector::Reduce(_, slot) = &collector &&
            !initial_value.is_undefined()
        {
            slot.set(initial_value);
        }
        self.collect(cx, collector, options, true)
    }
}
