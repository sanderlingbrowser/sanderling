/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::mem;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::rust::HandleValue;
use script_bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_weak_referenceable_dom_object_with_proto};

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::codegen::Bindings::ObservableBinding::SubscriberMethods;
use crate::dom::bindings::codegen::Bindings::VoidFunctionBinding::VoidFunction;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorToJsval};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::globalscope::GlobalScope;
use crate::dom::observables::observer::Observer;
use crate::dom::window::Window;
use crate::realms::enter_auto_realm;

/// Whether observables may still call callbacks: not in documents that aren't fully active.
pub(crate) fn may_run(global: &GlobalScope) -> bool {
    global
        .downcast::<Window>()
        .is_none_or(|window| window.Document().is_fully_active())
}

/// Native operators call each other without JavaScript in between, so they have to look at the
/// stack themselves. Where too little is left, this reports an error.
pub(crate) fn has_stack(cx: &mut JSContext, global: &GlobalScope) -> bool {
    if js::rust::has_native_stack(cx) {
        return true;
    }
    rooted!(&in(cx) let mut error = UndefinedValue());
    Error::Range(c"Maximum call stack size exceeded".to_owned()).to_jsval(
        cx,
        global,
        error.handle_mut(),
    );
    global.report_an_exception(cx, error.handle());
    false
}

/// <https://wicg.github.io/observable/#subscriber>
#[dom_struct]
pub(crate) struct Subscriber {
    reflector: Reflector,
    active: Cell<bool>,
    /// The signal of the "subscription controller".
    signal: Dom<AbortSignal>,
    #[ignore_malloc_size_of = "Rc"]
    teardowns: DomRefCell<Vec<TracedCallback<VoidFunction>>>,
    #[ignore_malloc_size_of = "Rc"]
    observers: DomRefCell<Vec<Rc<Observer>>>,
}

impl Subscriber {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Subscriber> {
        let signal = AbortSignal::new_with_proto(cx, global, None);
        reflect_weak_referenceable_dom_object_with_proto(
            cx,
            Rc::new(Subscriber {
                reflector: Reflector::new(),
                active: Cell::new(true),
                signal: Dom::from_ref(&signal),
                teardowns: Default::default(),
                observers: Default::default(),
            }),
            global,
            None,
        )
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.get()
    }

    pub(crate) fn signal(&self) -> &AbortSignal {
        &self.signal
    }

    pub(crate) fn add_observer(&self, observer: &Rc<Observer>) {
        self.observers.borrow_mut().push(observer.clone());
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-next>
    pub(crate) fn next(&self, cx: &mut JSContext, value: HandleValue) {
        let global = self.global();
        if !self.is_active() || !may_run(&global) || !has_stack(cx, &global) {
            return;
        }
        rooted_vec!(let observers <- self.observers.borrow().iter().cloned());
        for observer in observers.iter() {
            observer.next(cx, value);
        }
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-error>
    pub(crate) fn error(&self, cx: &mut JSContext, error: HandleValue) {
        let global = self.global();
        if !may_run(&global) {
            return;
        }
        if !self.is_active() {
            global.report_an_exception(cx, error);
            return;
        }
        if !has_stack(cx, &global) {
            return;
        }
        // The tests want the error as the signal's reason, unlike the specification.
        self.close(cx, error);
        rooted_vec!(let observers <- self.observers.borrow().iter().cloned());
        for observer in observers.iter() {
            observer.error(cx, error);
        }
        self.release();
    }

    /// Runs `error` with an exception that a callback or the engine has thrown.
    pub(crate) fn fail(&self, cx: &mut JSContext, error: Error) {
        rooted!(&in(cx) let mut value = UndefinedValue());
        error.to_jsval(cx, &self.global(), value.handle_mut());
        self.error(cx, value.handle());
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-complete>
    pub(crate) fn complete(&self, cx: &mut JSContext) {
        let global = self.global();
        if !self.is_active() || !may_run(&global) || !has_stack(cx, &global) {
            return;
        }
        self.close(cx, HandleValue::undefined());
        rooted_vec!(let observers <- self.observers.borrow().iter().cloned());
        for observer in observers.iter() {
            observer.complete(cx);
        }
        self.release();
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-addteardown>
    pub(crate) fn add_teardown(&self, cx: &mut JSContext, teardown: &TracedCallback<VoidFunction>) {
        if !may_run(&self.global()) {
            return;
        }
        if self.is_active() {
            self.teardowns.borrow_mut().push(teardown.clone());
        } else {
            let _ = teardown.Call__(cx, ExceptionHandling::Report);
        }
    }

    /// <https://wicg.github.io/observable/#close-a-subscription>
    pub(crate) fn close(&self, cx: &mut JSContext, reason: HandleValue) {
        if !self.active.replace(false) {
            return;
        }
        let global = self.global();
        if !has_stack(cx, &global) {
            return;
        }
        {
            let mut realm = enter_auto_realm(cx, &*global);
            self.signal.signal_abort(&mut realm.current_realm(), reason);
        }
        rooted_vec!(let teardowns <- mem::take(&mut *self.teardowns.borrow_mut()).into_iter());
        for teardown in teardowns.iter().rev() {
            if !may_run(&global) {
                break;
            }
            let _ = teardown.Call__(cx, ExceptionHandling::Report);
        }
    }

    /// What happens when the signal that `observer` has subscribed with is aborted.
    pub(crate) fn unsubscribe(
        &self,
        cx: &mut JSContext,
        observer: &Rc<Observer>,
        reason: HandleValue,
    ) {
        observer.aborted(cx, reason);
        if observer.owns_signal() &&
            let Some(signal) = observer.signal()
        {
            signal.detach();
        }
        if !self.is_active() {
            return;
        }
        let is_empty = {
            let mut observers = self.observers.borrow_mut();
            observers.retain(|other| !Rc::ptr_eq(other, observer));
            observers.is_empty()
        };
        if is_empty {
            self.close(cx, reason);
        }
    }

    /// Lets go of the observers, and takes the abort algorithms back that the signals of the
    /// observers have for this subscription. Signals can live much longer than it.
    fn release(&self) {
        let observers = mem::take(&mut *self.observers.borrow_mut());
        for observer in observers.iter() {
            let Some(signal) = observer.signal() else {
                continue;
            };
            signal.remove_algorithms(|algorithm| {
                matches!(algorithm, AbortAlgorithm::Unsubscribe(_, other)
                    if Rc::ptr_eq(other, observer))
            });
            if observer.owns_signal() {
                signal.detach();
            }
        }
    }
}

impl SubscriberMethods<crate::DomTypeHolder> for Subscriber {
    /// <https://wicg.github.io/observable/#dom-subscriber-next>
    fn Next(&self, cx: &mut JSContext, value: HandleValue) {
        self.next(cx, value);
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-error>
    fn Error(&self, cx: &mut JSContext, error: HandleValue) {
        self.error(cx, error);
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-complete>
    fn Complete(&self, cx: &mut JSContext) {
        self.complete(cx);
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-addteardown>
    fn AddTeardown(&self, cx: &mut JSContext, teardown: RootedCallback<VoidFunction>) {
        self.add_teardown(cx, &teardown.to_traced());
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-active>
    fn Active(&self) -> bool {
        self.is_active()
    }

    /// <https://wicg.github.io/observable/#dom-subscriber-signal>
    fn Signal(&self) -> DomRoot<AbortSignal> {
        DomRoot::from_ref(&*self.signal)
    }
}
