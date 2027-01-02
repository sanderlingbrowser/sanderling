/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use net_traits::service_workers::WireRequest;
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_base::generic_channel::{GenericCallback, GenericSend};
use storage_traits::cache_storage::{
    CacheAnswer, CacheError, CacheOperation, CacheQuery, CacheResult, CacheStorageThreadMessage,
};

use crate::dom::bindings::codegen::Bindings::CacheBinding::CacheQueryOptions;
use crate::dom::bindings::codegen::Bindings::CacheStorageBinding::{
    CacheStorageMethods, MultiCacheQueryOptions,
};
use crate::dom::bindings::codegen::Bindings::RequestBinding::{RequestInfo, RequestInit};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::utils::to_frozen_array;
use crate::dom::globalscope::GlobalScope;
use crate::dom::headers::Guard;
use crate::dom::request::Request;
use crate::dom::response::Response;
use crate::dom::serviceworker::cache::Cache;
use crate::dom::serviceworker::wire::{request_from_wire, response_from_wire, wire_request};
use crate::dom::{Promise, RootedPromise, TracedPromise};
use crate::realms::enter_auto_realm;

/// What a promise is for, if the kind of the result does not say it.
#[derive(Clone, Copy, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum Wanted {
    /// The first response, or `undefined`.
    One,
    /// `put()` and the like: not allowed is another error than not possible.
    Stored,
    Other,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Pending {
    promise: TracedPromise,
    wanted: Wanted,
}

/// <https://w3c.github.io/ServiceWorker/#cachestorage>
#[dom_struct]
pub(crate) struct CacheStorage {
    reflector_: Reflector,

    #[no_trace]
    callback: RefCell<Option<GenericCallback<CacheAnswer>>>,

    /// Sanderling: the promises by the number of the question. Answers do not come in the order of the
    /// questions, because the browser may have to wait for the body of a response.
    pending: DomRefCell<FxHashMap<u64, Pending>>,
    next_number: Cell<u64>,
}

impl CacheStorage {
    fn new_inherited() -> CacheStorage {
        CacheStorage {
            reflector_: Reflector::new(),
            callback: Default::default(),
            pending: Default::default(),
            next_number: Default::default(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<CacheStorage> {
        reflect_dom_object(cx, Box::new(CacheStorage::new_inherited()), global)
    }

    /// Setup the callback to the backend service, if this hasn't been done already.
    fn get_or_setup_callback(&self) -> Option<GenericCallback<CacheAnswer>> {
        if let Some(callback) = self.callback.borrow().as_ref() {
            return Some(callback.clone());
        }

        let storage = Trusted::new(self);
        let task_source = self
            .global()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let callback = GenericCallback::new(move |answer| {
            let storage = storage.clone();
            let answer: CacheAnswer = match answer {
                Ok(answer) => answer,
                Err(error) => {
                    error!("Error in CacheStorage callback {:?}.", error);
                    return;
                },
            };
            task_source.queue(task!(answer_question_about_caches: move |cx| {
                storage.root().handle_answer(cx, answer);
            }));
        });
        match callback {
            Ok(callback) => {
                *self.callback.borrow_mut() = Some(callback.clone());
                Some(callback)
            },
            Err(error) => {
                error!("Could not create CacheStorage callback: {error:?}");
                None
            },
        }
    }

    /// Sanderling: has the browser do something, and settles the promise when it is done.
    pub(crate) fn ask(
        &self,
        cx: &mut JSContext,
        promise: &RootedPromise,
        wanted: Wanted,
        operation: CacheOperation,
    ) {
        let global = self.global();
        // Documents without an origin, such as sandboxed ones, have no storage.
        let origin = global.origin().immutable().clone();
        let place = global.frame_place().filter(|_| origin.is_tuple());
        let Some(place) = place else {
            return promise.reject_error(
                cx,
                Error::Security(Some("This page can have no caches.".to_owned())),
            );
        };
        let number = self.next_number.get();
        self.next_number.set(number + 1);
        let is_sent = self.get_or_setup_callback().is_some_and(|callback| {
            let message = CacheStorageThreadMessage::Operation {
                origin,
                place,
                client: global.pipeline_id(),
                number,
                operation,
                callback,
            };
            let storage = global.storage_threads().clone();
            global.when_opened(move || {
                let _ = GenericSend::send(&storage, message);
            });
            true
        });
        if !is_sent {
            return promise.reject_error(cx, error_of(CacheError::Failed, wanted));
        }
        let pending = Pending {
            promise: promise.to_traced(),
            wanted,
        };
        self.pending.borrow_mut().insert(number, pending);
    }

    fn handle_answer(&self, cx: &mut JSContext, answer: CacheAnswer) {
        let Some(Pending { promise, wanted }) = self.pending.borrow_mut().remove(&answer.number)
        else {
            error!("No question about a cache for this answer.");
            return;
        };
        let promise = promise.root(cx);
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx: &mut _ = &mut realm.current_realm();
        match answer.result {
            Ok(CacheResult::Done) => promise.resolve_native(cx, &()),
            Ok(CacheResult::Bool(value)) => promise.resolve_native(cx, &value),
            Ok(CacheResult::Opened(id)) => {
                let cache = Cache::new(cx, &global, self, id);
                promise.resolve_native(cx, &cache);
            },
            Ok(CacheResult::Names(names)) => {
                let names: Vec<_> = names.into_iter().map(DOMString::from).collect();
                promise.resolve_native(cx, &names);
            },
            Ok(CacheResult::Responses(responses)) if wanted == Wanted::One => {
                match responses.into_iter().next() {
                    Some(response) => {
                        let response = response_from_wire(cx, &global, response);
                        promise.resolve_native(cx, &response);
                    },
                    None => promise.resolve_native(cx, &()),
                }
            },
            Ok(CacheResult::Responses(responses)) => {
                let responses: Vec<DomRoot<Response>> = responses
                    .into_iter()
                    .map(|response| response_from_wire(cx, &global, response))
                    .collect();
                rooted!(&in(cx) let mut array = UndefinedValue());
                to_frozen_array(cx, &responses, array.handle_mut());
                promise.resolve(cx, array.handle());
            },
            Ok(CacheResult::Requests(requests)) => {
                let requests: Vec<DomRoot<Request>> = requests
                    .into_iter()
                    .map(|request| request_from_wire(cx, &global, request, Guard::Immutable))
                    .collect();
                rooted!(&in(cx) let mut array = UndefinedValue());
                to_frozen_array(cx, &requests, array.handle_mut());
                promise.resolve(cx, array.handle());
            },
            Err(error) => promise.reject_error(cx, error_of(error, wanted)),
        }
    }
}

fn error_of(error: CacheError, wanted: Wanted) -> Error {
    match error {
        CacheError::Duplicate => {
            Error::InvalidState(Some("Two of the requests are the same.".to_owned()))
        },
        CacheError::QuotaExceeded => Error::QuotaExceeded {
            quota: None,
            requested: None,
        },
        CacheError::Failed if wanted == Wanted::Stored => {
            Error::Type(c"The response could not be stored".to_owned())
        },
        CacheError::Failed => Error::Operation(Some("The cache could not be used.".to_owned())),
    }
}

pub(crate) fn query_of(options: &CacheQueryOptions) -> CacheQuery {
    CacheQuery {
        ignore_search: options.ignoreSearch,
        ignore_method: options.ignoreMethod,
        ignore_vary: options.ignoreVary,
    }
}

/// A request as the methods of caches take it: an address is one for the constructor of `Request`.
pub(crate) fn request_of(
    cx: &mut JSContext,
    global: &GlobalScope,
    info: RequestInfo,
) -> Fallible<DomRoot<Request>> {
    match info {
        RequestInfo::Request(request) => Ok(request),
        info => Request::constructor(cx, global, None, info, &RequestInit::empty(), None),
    }
}

/// The request to look for. `None` if nothing can match it, because it is not a `GET`.
pub(crate) fn wanted_request(
    cx: &mut JSContext,
    global: &GlobalScope,
    info: RequestInfo,
    options: &CacheQueryOptions,
) -> Fallible<Option<Box<WireRequest>>> {
    let request = request_of(cx, global, info)?;
    let wire = wire_request(cx, &request, None);
    let can_match = options.ignoreMethod || wire.method == "GET";
    Ok(can_match.then(|| Box::new(wire)))
}

impl CacheStorageMethods<crate::DomTypeHolder> for CacheStorage {
    /// <https://w3c.github.io/ServiceWorker/#cache-storage-match>
    fn Match(
        &self,
        cx: &mut JSContext,
        request: RequestInfo,
        options: &MultiCacheQueryOptions,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        match wanted_request(cx, &global, request, &options.parent) {
            Ok(Some(request)) => {
                let name = options.cacheName.as_ref().map(|name| name.to_string());
                let operation =
                    CacheOperation::MatchAny(name, request, query_of(&options.parent));
                self.ask(cx, &promise, Wanted::One, operation);
            },
            Ok(None) => promise.resolve_native(cx, &()),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-has>
    fn Has(&self, cx: &mut JSContext, cache_name: DOMString) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let operation = CacheOperation::Has(cache_name.to_string());
        self.ask(cx, &promise, Wanted::Other, operation);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cachestorage-open>
    fn Open(&self, cx: &mut JSContext, cache_name: DOMString) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let operation = CacheOperation::Open(cache_name.to_string());
        self.ask(cx, &promise, Wanted::Other, operation);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cachestorage-delete>
    fn Delete(&self, cx: &mut JSContext, cache_name: DOMString) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let operation = CacheOperation::DeleteCache(cache_name.to_string());
        self.ask(cx, &promise, Wanted::Other, operation);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-keys>
    fn Keys(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        self.ask(cx, &promise, Wanted::Other, CacheOperation::CacheNames);
        promise
    }
}
