/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::PageSwapEventBinding;
use crate::dom::bindings::codegen::Bindings::PageSwapEventBinding::PageSwapEventMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::navigationactivation::NavigationActivation;
use crate::dom::viewtransition::ViewTransition;
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#the-pageswapevent-interface>
#[dom_struct]
pub(crate) struct PageSwapEvent {
    event: Event,
    activation: Option<Dom<NavigationActivation>>,
    view_transition: Option<Dom<ViewTransition>>,
}

impl PageSwapEvent {
    fn new_inherited(
        activation: Option<&NavigationActivation>,
        view_transition: Option<&ViewTransition>,
    ) -> PageSwapEvent {
        PageSwapEvent {
            event: Event::new_inherited(),
            activation: activation.map(Dom::from_ref),
            view_transition: view_transition.map(Dom::from_ref),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        activation: Option<&NavigationActivation>,
        view_transition: Option<&ViewTransition>,
    ) -> DomRoot<PageSwapEvent> {
        Self::new_with_proto(cx, window, None, type_, bubbles, cancelable, activation, view_transition)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        activation: Option<&NavigationActivation>,
        view_transition: Option<&ViewTransition>,
    ) -> DomRoot<PageSwapEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(PageSwapEvent::new_inherited(activation, view_transition)),
            window,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        ev
    }
}

impl PageSwapEventMethods<crate::DomTypeHolder> for PageSwapEvent {
    /// <https://html.spec.whatwg.org/multipage/#pageswapevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &PageSwapEventBinding::PageSwapEventInit,
    ) -> DomRoot<PageSwapEvent> {
        PageSwapEvent::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
            init.activation.as_deref(),
            init.viewTransition.as_deref(),
        )
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pageswapevent-activation>
    fn GetActivation(&self) -> Option<DomRoot<NavigationActivation>> {
        self.activation.as_ref().map(|activation| DomRoot::from_ref(&**activation))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pageswapevent-viewtransition>
    fn GetViewTransition(&self) -> Option<DomRoot<ViewTransition>> {
        self.view_transition.as_ref().map(|s| DomRoot::from_ref(&**s))
    }
}
