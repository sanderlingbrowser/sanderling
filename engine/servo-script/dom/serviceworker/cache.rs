/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use net_traits::service_workers::{
    MOST_LARGE_IN_MESSAGE, WireBody, WireBytes, WireRequest, WireResponse,
};
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::conversions::root_from_handlevalue;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};
use storage_traits::cache_storage::{CacheId, CacheOperation, CacheQuery};

use crate::dom::bindings::codegen::Bindings::CacheBinding::{CacheMethods, CacheQueryOptions};
use crate::dom::bindings::codegen::Bindings::RequestBinding::{RequestInfo, RequestInit};
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{ResponseMethods, ResponseType};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::request::Request;
use crate::dom::response::Response;
use crate::dom::serviceworker::cachestorage::{
    CacheStorage, Wanted, query_of, request_of, wanted_request,
};
use crate::dom::serviceworker::wire::{wire_request, wire_response_without_body};
use crate::dom::{Promise, RootedPromise, TracedPromise};
use crate::fetch::body::{BodyMixin, read_whole_body};
use crate::fetch::fetch::Fetch;
use crate::realms::enter_auto_realm;

/// Entries of `put()`, `add()` or `addAll()` that are not complete yet.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Batch {
    promise: TracedPromise,
    #[no_trace]
    #[ignore_malloc_size_of = "Lasts only for a moment"]
    entries: Vec<Option<(WireRequest, WireResponse)>>,
    /// How many of them are `None`.
    missing: usize,
}

/// <https://w3c.github.io/ServiceWorker/#cache>
#[dom_struct]
pub(crate) struct Cache {
    reflector_: Reflector,

    /// Sanderling: all questions go through it.
    storage: Dom<CacheStorage>,

    /// Sanderling: the browser's number for
    /// <https://w3c.github.io/ServiceWorker/#dfn-relevant-request-response-list>. This is not the
    /// name, because another cache can have that later.
    #[no_trace]
    id: CacheId,

    batches: DomRefCell<FxHashMap<u64, Batch>>,
    next_batch: Cell<u64>,
}

impl Cache {
    fn new_inherited(storage: &CacheStorage, id: CacheId) -> Cache {
        Cache {
            reflector_: Reflector::new(),
            storage: Dom::from_ref(storage),
            id,
            batches: Default::default(),
            next_batch: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        storage: &CacheStorage,
        id: CacheId,
    ) -> DomRoot<Cache> {
        reflect_dom_object(cx, Box::new(Cache::new_inherited(storage, id)), global)
    }

    /// For `matchAll()` and `keys()`, where the request can be left out.
    fn ask_for_all(
        &self,
        cx: &mut JSContext,
        request: Option<RequestInfo>,
        options: &CacheQueryOptions,
        operation: fn(CacheId, Option<Box<WireRequest>>, CacheQuery) -> CacheOperation,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let request = match request.map(|request| wanted_request(cx, &global, request, options)) {
            None => None,
            Some(Ok(Some(request))) => Some(request),
            Some(Ok(None)) => {
                promise.resolve_native::<Vec<DomRoot<Request>>>(cx, &Vec::new());
                return promise;
            },
            Some(Err(error)) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        let operation = operation(self.id, request, query_of(options));
        self.storage.ask(cx, &promise, Wanted::Other, operation);
        promise
    }

    fn start_batch(&self, promise: &RootedPromise, count: usize) -> u64 {
        let number = self.next_batch.get();
        self.next_batch.set(number + 1);
        let batch = Batch {
            promise: promise.to_traced(),
            entries: (0..count).map(|_| None).collect(),
            missing: count,
        };
        self.batches.borrow_mut().insert(number, batch);
        number
    }

    /// The promise, if nothing has settled it yet. Nothing is stored of the batch then.
    fn end_batch(&self, cx: &JSContext, batch: u64) -> Option<RootedPromise> {
        let batch = self.batches.borrow_mut().remove(&batch);
        batch.map(|batch| batch.promise.root(cx))
    }

    fn fail(&self, cx: &mut JSContext, batch: u64, error: Error) {
        if let Some(promise) = self.end_batch(cx, batch) {
            promise.reject_error(cx, error);
        }
    }

    /// Reads the body, and then adds the entry.
    fn read(
        &self,
        cx: &mut JSContext,
        place: Place,
        request: WireRequest,
        response: &Response,
    ) {
        let mut wire = wire_response_without_body(cx, response);
        if response.body().is_none() {
            return self.add(cx, place, request, wire);
        }
        let cache = Trusted::new(self);
        let source = Trusted::new(response);
        read_whole_body(cx, response, move |cx, body| {
            let cache = cache.root();
            match body {
                Ok(body) => {
                    // Not yet in shared memory, as there can be too many.
                    wire.body = WireBody::Bytes(WireBytes::Small(body));
                    cache.add(cx, place, request, wire);
                },
                Err(()) => cache.fail_with_body(cx, place.batch, &source.root()),
            }
        });
    }

    /// Fails with the error that the body has ended with, such as the reason of an abort.
    fn fail_with_body(&self, cx: &mut JSContext, batch: u64, response: &Response) {
        let Some(stream) = response.body().filter(|stream| stream.is_errored()) else {
            let error = Error::Type(c"The body could not be read".to_owned());
            return self.fail(cx, batch, error);
        };
        if let Some(promise) = self.end_batch(cx, batch) {
            rooted!(&in(cx) let mut error = UndefinedValue());
            stream.get_stored_error(error.handle_mut());
            promise.reject(cx, error.handle());
        }
    }

    fn add(
        &self,
        cx: &mut JSContext,
        place: Place,
        request: WireRequest,
        response: WireResponse,
    ) {
        {
            let mut batches = self.batches.borrow_mut();
            let Some(batch) = batches.get_mut(&place.batch) else {
                return;
            };
            if let Some(entry) = batch.entries.get_mut(place.index) &&
                entry.replace((request, response)).is_none()
            {
                batch.missing -= 1;
            }
            if batch.missing > 0 {
                return;
            }
        }
        let batch = self.batches.borrow_mut().remove(&place.batch);
        let Some(Batch {
            promise, entries, ..
        }) = batch
        else {
            return;
        };
        let promise = promise.root(cx);
        let mut entries: Vec<_> = entries.into_iter().flatten().collect();
        let mut large = 0;
        for (_, response) in &mut entries {
            if large < MOST_LARGE_IN_MESSAGE &&
                let WireBody::Bytes(WireBytes::Small(body)) = &mut response.body
            {
                let bytes = WireBytes::new(std::mem::take(body));
                large += matches!(bytes, WireBytes::Large(_)) as usize;
                response.body = WireBody::Bytes(bytes);
            }
        }
        let operation = CacheOperation::Put(self.id, entries);
        self.storage.ask(cx, &promise, Wanted::Stored, operation);
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-addAll>
    fn fetch_all(&self, cx: &mut JSContext, requests: Vec<RequestInfo>) -> RootedPromise {
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let promise = Promise::new_in_realm(cx);

        // Step 3 and the first part of step 5: nothing is fetched if one of them is wrong.
        let requests = requests
            .into_iter()
            .map(|request| {
                let request = request_of(cx, &global, request)?;
                check_request(&request)?;
                Ok(request)
            })
            .collect::<Fallible<Vec<_>>>();
        let requests = match requests {
            Ok(requests) => requests,
            Err(error) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        if requests.is_empty() {
            promise.resolve_native(cx, &());
            return promise;
        }

        let batch = self.start_batch(&promise, requests.len());
        for (index, request) in requests.into_iter().enumerate() {
            let place = Place { batch, index };
            let wire = wire_request(cx, &request, None);
            let input = RequestInfo::Request(request);
            let fetched = Fetch(&global, input, &RequestInit::empty(), cx);
            let handler = PromiseNativeHandler::new(
                cx,
                &global,
                Some(Box::new(Fetched {
                    cache: Dom::from_ref(self),
                    place,
                    request: wire,
                })),
                Some(Box::new(NotFetched {
                    cache: Dom::from_ref(self),
                    place,
                })),
            );
            fetched.append_native_handler(cx, &handler);
        }
        promise
    }
}

/// Which entry of a batch this is.
#[derive(Clone, Copy, JSTraceable, MallocSizeOf)]
struct Place {
    batch: u64,
    index: usize,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Fetched {
    cache: Dom<Cache>,
    place: Place,
    #[no_trace]
    #[ignore_malloc_size_of = "Lasts only for a moment"]
    request: WireRequest,
}

impl Callback for Fetched {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let Ok(response) = root_from_handlevalue::<Response>(cx, value) else {
            let error = Error::Type(c"There was no response".to_owned());
            return self.cache.fail(cx, self.place.batch, error);
        };
        // Nothing to read if another one has failed already.
        if !self.cache.batches.borrow().contains_key(&self.place.batch) {
            return;
        }
        // This also refuses those that the page may not read, as their status is 0.
        let checked = if response.Type() == ResponseType::Error || !response.Ok() {
            Err(Error::Type(c"The response has a bad status".to_owned()))
        } else {
            check_response(cx, &response)
        };
        match checked {
            Ok(()) => self
                .cache
                .read(cx, self.place, self.request.clone(), &response),
            Err(error) => self.cache.fail(cx, self.place.batch, error),
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct NotFetched {
    cache: Dom<Cache>,
    place: Place,
}

impl Callback for NotFetched {
    fn callback(&self, cx: &mut CurrentRealm, error: HandleValue) {
        if let Some(promise) = self.cache.end_batch(cx, self.place.batch) {
            promise.reject(cx, error);
        }
    }
}

/// Only these can be stored.
fn check_request(request: &Request) -> Fallible<()> {
    let request = request.request();
    if !matches!(request.url().scheme(), "http" | "https") {
        return Err(Error::Type(
            c"Only requests for http and https can be stored".to_owned(),
        ));
    }
    if request.method != http::Method::GET {
        return Err(Error::Type(c"Only GET requests can be stored".to_owned()));
    }
    Ok(())
}

/// Of a response that the page may not read, only what the page sees counts, which is nothing.
fn check_response(cx: &mut JSContext, response: &Response) -> Fallible<()> {
    if response.Status() == 206 {
        return Err(Error::Type(
            c"A part of a file cannot be stored".to_owned(),
        ));
    }
    let headers = response.Headers(cx).get_headers_list();
    let varies_by_everything = headers.get_all("vary").iter().any(|value| {
        let mut names = value.as_bytes().split(|byte| *byte == b',');
        names.any(|name| name.trim_ascii() == b"*")
    });
    if varies_by_everything {
        return Err(Error::Type(
            c"A response with \"Vary: *\" cannot be stored".to_owned(),
        ));
    }
    Ok(())
}

impl CacheMethods<crate::DomTypeHolder> for Cache {
    /// <https://w3c.github.io/ServiceWorker/#cache-match>
    fn Match(
        &self,
        cx: &mut JSContext,
        request: RequestInfo,
        options: &CacheQueryOptions,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        match wanted_request(cx, &global, request, options) {
            Ok(Some(request)) => {
                let operation = CacheOperation::Match(self.id, request, query_of(options));
                self.storage.ask(cx, &promise, Wanted::One, operation);
            },
            Ok(None) => promise.resolve_native(cx, &()),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-matchall>
    fn MatchAll(
        &self,
        cx: &mut JSContext,
        request: Option<RequestInfo>,
        options: &CacheQueryOptions,
    ) -> RootedPromise {
        self.ask_for_all(cx, request, options, CacheOperation::MatchAll)
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-add>
    fn Add(&self, cx: &mut JSContext, request: RequestInfo) -> RootedPromise {
        self.fetch_all(cx, vec![request])
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-addAll>
    fn AddAll(&self, cx: &mut JSContext, requests: Vec<RequestInfo>) -> RootedPromise {
        self.fetch_all(cx, requests)
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-put>
    fn Put(
        &self,
        cx: &mut JSContext,
        request: RequestInfo,
        response: &Response,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let checked = request_of(cx, &global, request).and_then(|request| {
            check_request(&request)?;
            check_response(cx, response)?;
            if response.is_unusable() {
                return Err(Error::Type(
                    c"The body of the response is used or locked".to_owned(),
                ));
            }
            Ok(request)
        });
        match checked {
            Ok(request) => {
                let request = wire_request(cx, &request, None);
                let batch = self.start_batch(&promise, 1);
                self.read(cx, Place { batch, index: 0 }, request, response);
            },
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-delete>
    fn Delete(
        &self,
        cx: &mut JSContext,
        request: RequestInfo,
        options: &CacheQueryOptions,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        match wanted_request(cx, &global, request, options) {
            Ok(Some(request)) => {
                let operation = CacheOperation::Delete(self.id, request, query_of(options));
                self.storage.ask(cx, &promise, Wanted::Other, operation);
            },
            Ok(None) => promise.resolve_native(cx, &false),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-keys>
    fn Keys(
        &self,
        cx: &mut JSContext,
        request: Option<RequestInfo>,
        options: &CacheQueryOptions,
    ) -> RootedPromise {
        self.ask_for_all(cx, request, options, CacheOperation::Keys)
    }
}
