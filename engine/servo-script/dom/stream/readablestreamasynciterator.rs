/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: `for await (const chunk of stream)`.

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::HandleValue as SafeHandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::ReadableStreamBinding::ReadableStreamAsyncIteratorMethods;
use crate::dom::bindings::codegen::Bindings::ReadableStreamDefaultReaderBinding::ReadableStreamReadResult;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::stream::readablestreamdefaultreader::{ReadRequest, ReadableStreamDefaultReader};
use crate::dom::stream::readablestreamgenericreader::ReadableStreamGenericReader;

/// <https://webidl.spec.whatwg.org/#js-default-asynchronous-iterator-object>, for a
/// `ReadableStream`.
#[dom_struct]
pub(crate) struct ReadableStreamAsyncIterator {
    reflector_: Reflector,
    reader: Dom<ReadableStreamDefaultReader>,
    prevent_cancel: bool,
    /// What the last call gave out. The next one waits for it.
    ongoing: DomRefCell<Option<TracedPromise>>,
    is_finished: Cell<bool>,
}

/// Does a call's step once the one before is over, whatever came of it.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct StepLater {
    iterator: Dom<ReadableStreamAsyncIterator>,
    promise: TracedPromise,
    /// The value for `return()`, or `None` for `next()`.
    #[ignore_malloc_size_of = "mozjs"]
    returned: Option<Box<Heap<JSVal>>>,
}

impl Callback for StepLater {
    fn callback(&self, cx: &mut CurrentRealm, _: SafeHandleValue) {
        let promise = self.promise.root(cx);
        rooted!(&in(cx) let value = self.returned.as_ref().map_or(UndefinedValue(), |v| v.get()));
        let returned = self.returned.is_some().then(|| value.handle());
        self.iterator.run(cx, &promise, returned);
    }
}

/// Ends `return()`, with the value it was given, once the stream is cancelled.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Returned {
    promise: TracedPromise,
    #[ignore_malloc_size_of = "mozjs"]
    value: Box<Heap<JSVal>>,
}

impl Callback for Returned {
    fn callback(&self, cx: &mut CurrentRealm, _: SafeHandleValue) {
        resolve_done(cx, &self.promise, self.value.get());
    }
}

/// Hands on why the stream could not be cancelled.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct NotReturned {
    promise: TracedPromise,
}

impl Callback for NotReturned {
    fn callback(&self, cx: &mut CurrentRealm, reason: SafeHandleValue) {
        self.promise.reject_native(cx, &reason);
    }
}

fn resolve_done(cx: &mut JSContext, promise: &TracedPromise, value: JSVal) {
    promise.resolve_native(
        cx,
        &ReadableStreamReadResult {
            done: Some(true),
            value: Heap::boxed(value),
        },
    );
}

impl ReadableStreamAsyncIterator {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        reader: &ReadableStreamDefaultReader,
        prevent_cancel: bool,
    ) -> DomRoot<Self> {
        let iterator = Self {
            reflector_: Reflector::new(),
            reader: Dom::from_ref(reader),
            prevent_cancel,
            ongoing: Default::default(),
            is_finished: Cell::new(false),
        };
        reflect_dom_object(cx, Box::new(iterator), global)
    }

    /// The stream has ended, or failed: it is given back.
    pub(crate) fn finish(&self, cx: &mut JSContext) {
        self.is_finished.set(true);
        if self.reader.get_stream().is_some() {
            self.reader.release(cx).expect("the iterator has the stream");
        }
    }

    /// `return()`s the value, or goes to the next chunk without one: now, or after the calls
    /// before.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn take_turn(&self, cx: &mut JSContext, returned: Option<SafeHandleValue>) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let before = self.ongoing.borrow().as_ref().map(|before| before.root(cx));
        *self.ongoing.borrow_mut() = Some(promise.to_traced());
        let Some(before) = before.filter(|before| before.is_pending()) else {
            self.run(cx, &promise, returned);
            return promise;
        };
        let later = || -> Option<Box<dyn Callback>> {
            Some(Box::new(StepLater {
                iterator: Dom::from_ref(self),
                promise: promise.to_traced(),
                returned: returned.map(|value| Heap::boxed(value.get())),
            }))
        };
        let handler = PromiseNativeHandler::new(cx, &global, later(), later());
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        before.append_native_handler(&mut realm.current_realm(), &handler);
        promise
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn run(&self, cx: &mut JSContext, promise: &RootedPromise, returned: Option<SafeHandleValue>) {
        let promise = promise.to_traced();
        match returned {
            None if self.is_finished.get() => resolve_done(cx, &promise, UndefinedValue()),
            // <https://streams.spec.whatwg.org/#rs-get-iterator>
            None => {
                rooted!(&in(cx) let request = ReadRequest::Iterate {
                    iterator: Dom::from_ref(self),
                    promise,
                });
                self.reader.read(cx, &request);
            },
            Some(value) if self.is_finished.replace(true) => {
                resolve_done(cx, &promise, value.get())
            },
            // <https://streams.spec.whatwg.org/#rs-asynciterator-prototype-return>
            Some(value) if self.prevent_cancel => {
                self.finish(cx);
                resolve_done(cx, &promise, value.get());
            },
            Some(value) => {
                let global = self.global();
                let cancelled = self.reader.generic_cancel(cx, &global, value);
                self.finish(cx);
                let handler = PromiseNativeHandler::new(
                    cx,
                    &global,
                    Some(Box::new(Returned {
                        promise: promise.clone(),
                        value: Heap::boxed(value.get()),
                    })),
                    Some(Box::new(NotReturned { promise })),
                );
                let mut realm = crate::realms::enter_auto_realm(cx, &*global);
                cancelled.append_native_handler(&mut realm.current_realm(), &handler);
            },
        }
    }
}

impl ReadableStreamAsyncIteratorMethods<crate::DomTypeHolder> for ReadableStreamAsyncIterator {
    /// <https://webidl.spec.whatwg.org/#js-asynchronous-iterator-prototype-object>
    fn Next(&self, cx: &mut JSContext) -> RootedPromise {
        self.take_turn(cx, None)
    }

    /// <https://webidl.spec.whatwg.org/#js-asynchronous-iterator-prototype-object>
    fn Return(&self, cx: &mut JSContext, value: SafeHandleValue) -> RootedPromise {
        self.take_turn(cx, Some(value))
    }
}
