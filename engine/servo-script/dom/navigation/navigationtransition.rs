/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationTransitionMethods, NavigationType,
};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::navigationdestination::NavigationDestination;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigationtransition>
#[dom_struct]
pub(crate) struct NavigationTransition {
    reflector_: Reflector,
    navigation_type: NavigationType,
    from: Dom<NavigationHistoryEntry>,
    to: Dom<NavigationDestination>,
    committed: TracedPromise,
    finished: TracedPromise,
}

impl NavigationTransition {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        navigation_type: NavigationType,
        from: &NavigationHistoryEntry,
        to: &NavigationDestination,
    ) -> DomRoot<Self> {
        let committed = Promise::new(cx, window.as_global_scope());
        let finished = Promise::new(cx, window.as_global_scope());
        // Pages that don't look at them should not hear of errors through them.
        committed.set_promise_is_handled(cx);
        finished.set_promise_is_handled(cx);
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                navigation_type,
                from: Dom::from_ref(from),
                to: Dom::from_ref(to),
                committed: committed.to_traced(),
                finished: finished.to_traced(),
            }),
            window,
        )
    }

    pub(crate) fn committed(&self, cx: &JSContext) -> RootedPromise {
        self.committed.root(cx)
    }

    pub(crate) fn finished(&self, cx: &JSContext) -> RootedPromise {
        self.finished.root(cx)
    }
}

impl NavigationTransitionMethods<crate::DomTypeHolder> for NavigationTransition {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigationtransition-navigationtype>
    fn NavigationType(&self) -> NavigationType {
        self.navigation_type
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationtransition-from>
    fn From(&self) -> DomRoot<NavigationHistoryEntry> {
        DomRoot::from_ref(&self.from)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationtransition-to>
    fn To(&self) -> DomRoot<NavigationDestination> {
        DomRoot::from_ref(&self.to)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationtransition-committed>
    fn Committed(&self, cx: &mut JSContext) -> RootedPromise {
        self.committed(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationtransition-finished>
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        self.finished(cx)
    }
}
