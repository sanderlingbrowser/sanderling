/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
//! Observables from iterables and async iterables, whose iterators are closed on abort.

use std::cell::Cell;
use std::ffi::CStr;
use std::rc::Rc;

use js::context::JSContext;
use js::jsapi::{HandleValueArray, Heap, IsCallable, SymbolCode};
use js::jsid::SymbolId;
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::wrappers2::{Call, GetWellKnownSymbol};
use js::rust::{HandleValue, MutableHandleValue, ToBoolean};
use script_bindings::js::{JS_GetProperty, JS_GetPropertyById};
use script_bindings::settings_stack::{run_a_callback, run_a_script};

use crate::DomTypeHolder;
use crate::dom::abortsignal::AbortAlgorithm;
use crate::dom::bindings::error::{Error, ErrorToJsval, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::Dom;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::subscriber::Subscriber;
use crate::realms::enter_auto_realm;

/// <https://tc39.es/ecma262/#sec-iterator-records>
#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct IteratorRecord {
    iterator: Box<Heap<JSVal>>,
    next: Box<Heap<JSVal>>,
    kind: IteratorKind,
    is_done: Cell<bool>,
    /// The global that has subscribed. An abort may come from another one.
    incumbent: Option<Dom<GlobalScope>>,
}

#[derive(Clone, Copy, JSTraceable, PartialEq)]
pub(crate) enum IteratorKind {
    Sync,
    Async,
    /// <https://tc39.es/ecma262/#sec-async-from-sync-iterator-objects>
    AsyncFromSync,
}

/// The value of a property of any object or value of a page.
fn get(
    cx: &mut JSContext,
    value: HandleValue,
    name: &CStr,
    result: MutableHandleValue,
) -> Fallible<()> {
    rooted!(&in(cx) let object = value.to_object());
    if JS_GetProperty(cx, object.handle(), name, result) {
        Ok(())
    } else {
        Err(Error::JSFailed)
    }
}

#[expect(unsafe_code)]
fn check_method(method: HandleValue) -> Fallible<bool> {
    if method.is_null_or_undefined() {
        return Ok(false);
    }
    // SAFETY: The value is an object, and rooted by the caller.
    if method.is_object() && unsafe { IsCallable(method.to_object()) } {
        return Ok(true);
    }
    Err(Error::Type(c"The method is not a function".to_owned()))
}

/// <https://tc39.es/ecma262/#sec-getmethod> for a well-known symbol. `value` has to be an object.
#[expect(unsafe_code)]
pub(crate) fn get_symbol_method(
    cx: &mut JSContext,
    value: HandleValue,
    symbol: SymbolCode,
    mut method: MutableHandleValue,
) -> Fallible<bool> {
    rooted!(&in(cx) let object = value.to_object());
    // SAFETY: Well-known symbols exist as long as the context.
    rooted!(&in(cx) let id = SymbolId(unsafe { GetWellKnownSymbol(cx, symbol) }));
    if !JS_GetPropertyById(cx, object.handle(), id.handle(), method.reborrow()) {
        return Err(Error::JSFailed);
    }
    check_method(method.handle())
}

#[expect(unsafe_code)]
fn call(
    cx: &mut JSContext,
    this: HandleValue,
    function: HandleValue,
    argument: Option<HandleValue>,
    result: MutableHandleValue,
) -> Fallible<()> {
    rooted!(&in(cx) let arguments: Vec<JSVal> =
        argument.iter().map(|argument| argument.get()).collect());
    // SAFETY: Everything is rooted, and `Call` checks that `function` can be called.
    let is_done = unsafe {
        Call(
            cx,
            this,
            function,
            &HandleValueArray::from(&arguments),
            result,
        )
    };
    if is_done {
        Ok(())
    } else {
        Err(Error::JSFailed)
    }
}

fn not_an_object() -> Error {
    Error::Type(c"The iterator result is not an Object".to_owned())
}

/// <https://wicg.github.io/observable/#from-iterable-conversion>
pub(crate) fn subscribe_to_iterable(
    cx: &mut JSContext,
    subscriber: &Subscriber,
    iterable: HandleValue,
) {
    let Some(record) = open(cx, subscriber, iterable, IteratorKind::Sync) else {
        return;
    };
    rooted!(&in(cx) let mut value = UndefinedValue());
    loop {
        match record.step_value(cx, value.handle_mut()) {
            Err(error) => {
                record.is_done.set(true);
                return subscriber.fail(cx, error);
            },
            Ok(false) => {
                record.is_done.set(true);
                return subscriber.complete(cx);
            },
            Ok(true) => subscriber.next(cx, value.handle()),
        }
        if subscriber.signal().aborted() {
            return;
        }
    }
}

/// <https://wicg.github.io/observable/#from-async-iterable-conversion>
pub(crate) fn subscribe_to_async_iterable(
    cx: &mut JSContext,
    subscriber: &Subscriber,
    iterable: HandleValue,
) {
    if let Some(record) = open(cx, subscriber, iterable, IteratorKind::Async) {
        step_async(cx, subscriber, &record);
    }
}

/// <https://tc39.es/ecma262/#sec-getiterator>, and everything until the first step.
#[cfg_attr(crown, expect(crown::unrooted_must_root))]
fn open(
    cx: &mut JSContext,
    subscriber: &Subscriber,
    iterable: HandleValue,
    mut kind: IteratorKind,
) -> Option<Rc<IteratorRecord>> {
    if subscriber.signal().aborted() {
        return None;
    }
    rooted!(&in(cx) let mut iterator = UndefinedValue());
    if let Err(error) = get_iterator(cx, iterable, &mut kind, iterator.handle_mut()) {
        subscriber.fail(cx, error);
        return None;
    }
    rooted!(&in(cx) let mut next = UndefinedValue());
    if let Err(error) = get(cx, iterator.handle(), c"next", next.handle_mut()) {
        if kind == IteratorKind::Sync {
            subscriber.fail(cx, error);
        } else {
            // This arrives later, like all other errors of async iterators.
            let global = subscriber.global();
            rooted!(&in(cx) let mut reason = UndefinedValue());
            error.to_jsval(cx, &global, reason.handle_mut());
            let promise = Promise::new_rejected(cx, &global, reason.get());
            react(cx, subscriber, &promise, None, None);
        }
        return None;
    }
    if subscriber.signal().aborted() {
        return None;
    }
    let incumbent = GlobalScope::incumbent();
    let record = Rc::new(IteratorRecord {
        iterator: Heap::boxed(iterator.get()),
        next: Heap::boxed(next.get()),
        kind,
        is_done: Cell::new(false),
        incumbent: incumbent.as_deref().map(Dom::from_ref),
    });
    // The signal keeps the record alive, and `subscriber` keeps the signal.
    subscriber.signal().add(&AbortAlgorithm::CloseIterator(
        Dom::from_ref(subscriber),
        record.clone(),
    ));
    Some(record)
}

fn get_iterator(
    cx: &mut JSContext,
    iterable: HandleValue,
    kind: &mut IteratorKind,
    mut iterator: MutableHandleValue,
) -> Fallible<()> {
    rooted!(&in(cx) let mut method = UndefinedValue());
    let mut has_method = false;
    if *kind == IteratorKind::Async {
        has_method =
            get_symbol_method(cx, iterable, SymbolCode::asyncIterator, method.handle_mut())?;
        if !has_method {
            *kind = IteratorKind::AsyncFromSync;
        }
    }
    if !has_method && !get_symbol_method(cx, iterable, SymbolCode::iterator, method.handle_mut())? {
        return Err(Error::Type(c"The value is not iterable".to_owned()));
    }
    call(cx, iterable, method.handle(), None, iterator.reborrow())?;
    if iterator.is_object() {
        Ok(())
    } else {
        Err(Error::Type(c"The iterator is not an Object".to_owned()))
    }
}

impl IteratorRecord {
    /// Calls `next()`. The caller has to keep the record alive.
    fn call_next(&self, cx: &mut JSContext, result: MutableHandleValue) -> Fallible<()> {
        rooted!(&in(cx) let iterator = self.iterator.get());
        rooted!(&in(cx) let next = self.next.get());
        call(cx, iterator.handle(), next.handle(), None, result)
    }

    /// <https://tc39.es/ecma262/#sec-iteratorstepvalue>, which is false at the end.
    fn step_value(&self, cx: &mut JSContext, value: MutableHandleValue) -> Fallible<bool> {
        rooted!(&in(cx) let mut result = UndefinedValue());
        self.call_next(cx, result.handle_mut())?;
        read_result(cx, result.handle(), value)
    }

    /// <https://tc39.es/ecma262/#sec-iteratorclose> and
    /// <https://tc39.es/ecma262/#sec-asynciteratorclose>, when the subscription is aborted.
    pub(crate) fn close(&self, cx: &mut JSContext, subscriber: &Subscriber, reason: HandleValue) {
        if self.is_done.replace(true) {
            return;
        }
        let global = subscriber.global();
        // An abort can come without a script, or from a script of another page.
        run_a_script::<DomTypeHolder, _, _>(cx, &global, |cx| {
            let mut realm = enter_auto_realm(cx, &*global);
            let cx = &mut realm.current_realm();
            let mut result = Ok(());
            match self.incumbent.as_deref() {
                Some(incumbent) => run_a_callback::<DomTypeHolder, _>(incumbent, || {
                    result = self.call_return(cx, reason);
                }),
                None => result = self.call_return(cx, reason),
            }
            let Err(error) = result else {
                return;
            };
            if self.kind == IteratorKind::Sync {
                // The subscription is over, so this reports the error.
                subscriber.fail(cx, error);
            } else {
                rooted!(&in(cx) let mut reason = UndefinedValue());
                error.to_jsval(cx, &global, reason.handle_mut());
                // Nobody handles it, so pages get an `unhandledrejection` event.
                Promise::new_rejected(cx, &global, reason.get());
            }
        });
    }

    fn call_return(&self, cx: &mut JSContext, reason: HandleValue) -> Fallible<()> {
        rooted!(&in(cx) let iterator = self.iterator.get());
        rooted!(&in(cx) let mut method = UndefinedValue());
        get(cx, iterator.handle(), c"return", method.handle_mut())?;
        if !check_method(method.handle())? {
            return Ok(());
        }
        let argument = (self.kind == IteratorKind::Async).then_some(reason);
        rooted!(&in(cx) let mut result = UndefinedValue());
        call(
            cx,
            iterator.handle(),
            method.handle(),
            argument,
            result.handle_mut(),
        )?;
        if result.is_object() {
            Ok(())
        } else {
            Err(Error::Type(
                c"The iterator's return() method has not returned an Object".to_owned(),
            ))
        }
    }
}

/// `done` and `value` of the result of `next()`. This is false at the end.
#[expect(unsafe_code)]
fn read_result(
    cx: &mut JSContext,
    result: HandleValue,
    value: MutableHandleValue,
) -> Fallible<bool> {
    if !result.is_object() {
        return Err(not_an_object());
    }
    rooted!(&in(cx) let mut done = UndefinedValue());
    get(cx, result, c"done", done.handle_mut())?;
    // SAFETY: The value is rooted.
    if unsafe { ToBoolean(done.handle()) } {
        return Ok(false);
    }
    get(cx, result, c"value", value)?;
    Ok(true)
}

/// The "nextAlgorithm" of <https://wicg.github.io/observable/#from-async-iterable-conversion>
#[cfg_attr(crown, expect(crown::unrooted_must_root))]
fn step_async(cx: &mut JSContext, subscriber: &Subscriber, record: &Rc<IteratorRecord>) {
    if subscriber.signal().aborted() {
        return;
    }
    let global = subscriber.global();
    let mut realm = enter_auto_realm(cx, &*global);
    let cx = &mut realm.current_realm();
    rooted!(&in(cx) let mut result = UndefinedValue());
    let mut called = record.call_next(cx, result.handle_mut());
    let mut step = Step::Result;
    if called.is_ok() && record.kind == IteratorKind::AsyncFromSync {
        // Here it's the value that may be a promise.
        rooted!(&in(cx) let mut value = UndefinedValue());
        called = read_result(cx, result.handle(), value.handle_mut()).map(|has_value| {
            step = if has_value { Step::Value } else { Step::Done };
        });
        result.set(value.get());
    }
    let promise = match called {
        Ok(()) => Promise::resolve_or_wrap_promise(cx, result.handle(), &global),
        Err(error) => {
            rooted!(&in(cx) let mut reason = UndefinedValue());
            error.to_jsval(cx, &global, reason.handle_mut());
            Promise::new_rejected(cx, &global, reason.get())
        },
    };
    react(cx, subscriber, &promise, Some(record), Some(step));
}

/// What a promise of an async iterator resolves with.
#[derive(Clone, Copy, JSTraceable)]
enum Step {
    /// An iterator result.
    Result,
    /// The value of one, from an iterator that isn't async.
    Value,
    Done,
}

#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct StepHandler {
    subscriber: Dom<Subscriber>,
    record: Option<Rc<IteratorRecord>>,
    /// None when this is for the rejection.
    step: Option<Step>,
}

impl malloc_size_of::MallocSizeOf for StepHandler {
    fn size_of(&self, _: &mut malloc_size_of::MallocSizeOfOps) -> usize {
        0
    }
}

#[cfg_attr(crown, expect(crown::unrooted_must_root))]
fn react(
    cx: &mut JSContext,
    subscriber: &Subscriber,
    promise: &Promise,
    record: Option<&Rc<IteratorRecord>>,
    step: Option<Step>,
) {
    let global = subscriber.global();
    let handler = |step| -> Option<Box<dyn Callback>> {
        Some(Box::new(StepHandler {
            subscriber: Dom::from_ref(subscriber),
            record: record.cloned(),
            step,
        }))
    };
    let handler = PromiseNativeHandler::new(cx, &global, handler(step), handler(None));
    let mut realm = enter_auto_realm(cx, &*global);
    promise.append_native_handler(&mut realm.current_realm(), &handler);
}

impl Callback for StepHandler {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let finish = || {
            if let Some(record) = &self.record {
                record.is_done.set(true);
            }
        };
        rooted!(&in(cx) let mut next = value.get());
        let has_value = match self.step {
            None => {
                finish();
                return self.subscriber.error(cx, value);
            },
            Some(Step::Value) => Ok(true),
            Some(Step::Done) => Ok(false),
            Some(Step::Result) => read_result(cx, value, next.handle_mut()),
        };
        match has_value {
            Ok(true) => {
                self.subscriber.next(cx, next.handle());
                if let Some(record) = &self.record {
                    step_async(cx, &self.subscriber, record);
                }
            },
            Ok(false) => {
                finish();
                self.subscriber.complete(cx);
            },
            Err(error) => {
                finish();
                self.subscriber.fail(cx, error);
            },
        }
    }
}

/// The reaction of <https://wicg.github.io/observable/#from-promise-conversion>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum PromiseReaction {
    Fulfilled(Dom<Subscriber>),
    Rejected(Dom<Subscriber>),
}

impl Callback for PromiseReaction {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        match self {
            PromiseReaction::Fulfilled(subscriber) => {
                subscriber.next(cx, value);
                subscriber.complete(cx);
            },
            PromiseReaction::Rejected(subscriber) => subscriber.error(cx, value),
        }
    }
}
