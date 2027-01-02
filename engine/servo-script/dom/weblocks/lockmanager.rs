/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use rustc_hash::FxBuildHasher;
use script_bindings::callback::{RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::domstring::TracedDOMString;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::GenericCallback;
use servo_constellation_traits::ScriptToConstellationMessage;
use servo_constellation_traits::web_locks::{
    WebLockClient, WebLockInfo, WebLockMode, WebLockNumber, WebLocksAnswer, WebLocksMessage,
    WhenTaken,
};
use uuid::Uuid;

use crate::conversions::Convert;
use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::callback::ExceptionHandling;
use crate::dom::bindings::codegen::Bindings::AbortSignalBinding::AbortSignalMethods;
use crate::dom::bindings::codegen::Bindings::LockManagerBinding::{
    LockGrantedCallback, LockInfo, LockManagerMethods, LockManagerSnapshot, LockMode, LockOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorToJsval};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::HashMapTracedValues;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::lock::Lock;
use crate::dom::window::Window;
use crate::realms::enter_auto_realm;

/// <https://w3c.github.io/web-locks/#lock-request>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Request {
    name: TracedDOMString,
    mode: LockMode,
    callback: TracedCallback<LockGrantedCallback>,
    /// What `request` has returned.
    promise: TracedPromise,
}

/// Added for Sanderling: <https://w3c.github.io/web-locks/#lockmanager>
///
/// The locks themselves are kept by the constellation, as all pages of an origin share them.
#[dom_struct]
pub(crate) struct LockManager {
    reflector_: Reflector,
    /// Set while the constellation knows this page or worker.
    #[no_trace]
    client: Cell<Option<WebLockClient>>,
    last_number: Cell<WebLockNumber>,
    waiting: DomRefCell<HashMapTracedValues<WebLockNumber, Request, FxBuildHasher>>,
    /// The promises of those that have their lock.
    held: DomRefCell<HashMapTracedValues<WebLockNumber, TracedPromise, FxBuildHasher>>,
    queries: DomRefCell<HashMapTracedValues<WebLockNumber, TracedPromise, FxBuildHasher>>,
}

impl LockManager {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<LockManager> {
        reflect_dom_object(
            cx,
            Box::new(LockManager {
                reflector_: Reflector::new(),
                client: Default::default(),
                last_number: Default::default(),
                waiting: DomRefCell::new(HashMapTracedValues::new_fx()),
                held: DomRefCell::new(HashMapTracedValues::new_fx()),
                queries: DomRefCell::new(HashMapTracedValues::new_fx()),
            }),
            global,
        )
    }

    fn next_number(&self) -> WebLockNumber {
        self.last_number.set(self.last_number.get() + 1);
        self.last_number.get()
    }

    fn send(&self, message: WebLocksMessage) {
        let global = self.global();
        let send = |client, message| {
            let constellation = global.script_to_constellation_chan().clone();
            let origin = global.origin().immutable().clone();
            // A page that nobody has opened must not make others wait.
            global.when_opened(move || {
                let _ = constellation.send(ScriptToConstellationMessage::WebLocks(
                    origin, client, message,
                ));
            });
        };
        let client = self.client.get().unwrap_or_else(|| {
            let client = WebLockClient(Uuid::new_v4());
            self.client.set(Some(client));
            let trusted = Trusted::new(self);
            let task_source = global.task_manager().dom_manipulation_task_source().to_sendable();
            let callback = GenericCallback::new(move |answer: Result<WebLocksAnswer, _>| {
                let Ok(answer) = answer else {
                    return;
                };
                let manager = trusted.clone();
                task_source.queue(task!(web_locks_answer: move |cx| {
                    manager.root().handle(cx, client, answer);
                }));
            })
            .expect("Could not create a callback");
            send(client, WebLocksMessage::NewClient(callback));
            client
        });
        send(client, message);
    }

    /// Gives all locks back, as the page is left or the worker ends. Returns whether there were
    /// any, or requests for some.
    pub(crate) fn give_all_back(&self) -> bool {
        let had_any = !self.waiting.borrow().is_empty() || !self.held.borrow().is_empty();
        if self.client.get().is_some() {
            self.send(WebLocksMessage::RemoveClient);
            self.client.set(None);
        }
        self.waiting.borrow_mut().0.clear();
        self.held.borrow_mut().0.clear();
        self.queries.borrow_mut().0.clear();
        had_any
    }

    /// <https://w3c.github.io/web-locks/#signal-to-abort-the-request>
    pub(crate) fn abort(&self, cx: &mut JSContext, number: WebLockNumber, reason: HandleValue) {
        let request = self.waiting.borrow_mut().remove(&number);
        if let Some(request) = request {
            let promise = request.promise.root(cx);
            self.send(WebLocksMessage::Release(number));
            promise.reject(cx, reason);
        }
    }

    fn handle(&self, cx: &mut JSContext, client: WebLockClient, answer: WebLocksAnswer) {
        // The page may have given everything back since.
        if self.client.get() != Some(client) {
            return;
        }
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        match answer {
            WebLocksAnswer::Granted(number) => self.call_back(cx, &global, number, true),
            WebLocksAnswer::Taken(number) => self.call_back(cx, &global, number, false),
            WebLocksAnswer::Refused(number) => {
                let request = self.waiting.borrow_mut().remove(&number);
                if let Some(request) = request {
                    let promise = request.promise.root(cx);
                    promise.reject_error(
                        cx,
                        Error::Operation(Some("This site has too many locks.".to_string())),
                    );
                }
            },
            WebLocksAnswer::Stolen(number) => {
                let promise = self.held.borrow_mut().remove(&number);
                if let Some(promise) = promise {
                    let promise = promise.root(cx);
                    promise.reject_error(
                        cx,
                        Error::Abort(Some("Another request has stolen the lock.".to_string())),
                    );
                }
            },
            WebLocksAnswer::Snapshot {
                number,
                held,
                pending,
            } => {
                let promise = self.queries.borrow_mut().remove(&number);
                if let Some(promise) = promise {
                    let promise = promise.root(cx);
                    let mut snapshot = LockManagerSnapshot::empty();
                    snapshot.held = Some(held.into_iter().map(Convert::convert).collect());
                    snapshot.pending = Some(pending.into_iter().map(Convert::convert).collect());
                    promise.resolve_native(cx, &snapshot);
                }
            },
        }
    }

    /// Calls the function of a request, and gives the lock back once its promise is settled.
    fn call_back(
        &self,
        cx: &mut CurrentRealm,
        global: &GlobalScope,
        number: WebLockNumber,
        has_lock: bool,
    ) {
        let request = self.waiting.borrow_mut().remove(&number);
        // If it was taken back in the meantime, the constellation hears of that too.
        let Some(request) = request else {
            return;
        };
        let promise = request.promise.root(cx);
        let callback = request.callback.root(cx);
        let lock =
            has_lock.then(|| Lock::new(cx, global, request.name.clone(), request.mode));
        if has_lock {
            self.held.borrow_mut().insert(number, promise.to_traced());
        }

        let result = match callback.Call__(cx, lock.as_deref(), ExceptionHandling::Rethrow) {
            Ok(result) => result,
            Err(error) => {
                rooted!(&in(cx) let mut reason = UndefinedValue());
                error.to_jsval(cx, global, reason.handle_mut());
                Promise::new_rejected(cx, global, reason.handle())
            },
        };
        let settled = |is_fulfilled| {
            Box::new(Settled {
                manager: Dom::from_ref(self),
                client: self.client.get(),
                number,
                promise: promise.to_traced(),
                is_fulfilled,
            }) as Box<dyn Callback>
        };
        let handler = PromiseNativeHandler::new(cx, global, Some(settled(true)), Some(settled(false)));
        result.append_native_handler(cx, &handler);
    }
}

impl js::gc::Rootable for Settled {}

/// The promise of the function has a result, so the lock is free again.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Settled {
    manager: Dom<LockManager>,
    #[no_trace]
    client: Option<WebLockClient>,
    number: WebLockNumber,
    promise: TracedPromise,
    is_fulfilled: bool,
}

impl Callback for Settled {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let was_held = self.manager.client.get() == self.client &&
            self.manager.held.borrow_mut().remove(&self.number).is_some();
        if was_held {
            self.manager.send(WebLocksMessage::Release(self.number));
        }
        let promise = self.promise.root(cx);
        if self.is_fulfilled {
            promise.resolve(cx, value);
        } else {
            promise.reject(cx, value);
        }
    }
}

impl LockManager {
    /// Why this page or worker can't have locks.
    fn refusal(&self) -> Option<Error> {
        let global = self.global();
        if global
            .downcast::<Window>()
            .is_some_and(|window| !window.Document().is_fully_active())
        {
            return Some(Error::InvalidState(Some(
                "The document is not active.".to_string(),
            )));
        }
        if !global.origin().is_tuple() {
            return Some(Error::Security(Some(
                "Access to the Locks API is denied in this context.".to_string(),
            )));
        }
        None
    }
}

impl LockManagerMethods<crate::DomTypeHolder> for LockManager {
    /// <https://w3c.github.io/web-locks/#dom-lockmanager-request>
    fn Request(
        &self,
        cx: &mut CurrentRealm,
        name: DOMString,
        callback: RootedCallback<LockGrantedCallback>,
    ) -> RootedPromise {
        self.Request_(cx, name, &LockOptions::empty(), callback)
    }

    /// <https://w3c.github.io/web-locks/#dom-lockmanager-request>
    fn Request_(
        &self,
        cx: &mut CurrentRealm,
        name: DOMString,
        options: &LockOptions,
        callback: RootedCallback<LockGrantedCallback>,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let not_supported = |message: &str| Some(Error::NotSupported(Some(message.to_string())));
        let refusal = self.refusal().or_else(|| {
            if name.str().starts_with('-') {
                not_supported("Names cannot start with '-'.")
            } else if options.steal && options.ifAvailable {
                not_supported("The 'steal' and 'ifAvailable' options cannot be used together.")
            } else if options.steal && options.mode != LockMode::Exclusive {
                not_supported("The 'steal' option may only be used with 'exclusive' locks.")
            } else if options.signal.is_some() && (options.steal || options.ifAvailable) {
                not_supported("The 'signal' option cannot be used with 'steal' or 'ifAvailable'.")
            } else {
                None
            }
        });
        if let Some(error) = refusal {
            promise.reject_error(cx, error);
            return promise;
        }
        let number = self.next_number();
        if let Some(signal) = &options.signal {
            if signal.aborted() {
                rooted!(&in(cx) let mut reason = UndefinedValue());
                signal.Reason(reason.handle_mut());
                promise.reject(cx, reason.handle());
                return promise;
            }
            signal.add(&AbortAlgorithm::WebLock(Dom::from_ref(self), number));
        }
        let mode = options.mode;
        let when_taken = if options.steal {
            WhenTaken::Steal
        } else if options.ifAvailable {
            WhenTaken::GiveUp
        } else {
            WhenTaken::Wait
        };
        let sent_name = String::from(name.str().to_owned());
        self.waiting.borrow_mut().insert(
            number,
            Request {
                name: name.traced(),
                mode,
                callback: callback.to_traced(),
                promise: promise.to_traced(),
            },
        );
        self.send(WebLocksMessage::Request {
            number,
            name: sent_name,
            mode: mode.convert(),
            when_taken,
        });
        promise
    }

    /// <https://w3c.github.io/web-locks/#dom-lockmanager-query>
    fn Query(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if let Some(error) = self.refusal() {
            promise.reject_error(cx, error);
            return promise;
        }
        let number = self.next_number();
        self.queries
            .borrow_mut()
            .insert(number, promise.to_traced());
        self.send(WebLocksMessage::Query(number));
        promise
    }
}

impl Convert<WebLockMode> for LockMode {
    fn convert(self) -> WebLockMode {
        match self {
            LockMode::Shared => WebLockMode::Shared,
            LockMode::Exclusive => WebLockMode::Exclusive,
        }
    }
}

impl Convert<LockInfo> for WebLockInfo {
    fn convert(self) -> LockInfo {
        LockInfo {
            name: Some(DOMString::from(self.name)),
            mode: Some(match self.mode {
                WebLockMode::Shared => LockMode::Shared,
                WebLockMode::Exclusive => LockMode::Exclusive,
            }),
            clientId: Some(DOMString::from(self.client.0.to_string())),
        }
    }
}
