/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::PageRevealEventBinding;
use crate::dom::bindings::codegen::Bindings::PageRevealEventBinding::PageRevealEventMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::viewtransition::ViewTransition;
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#the-pagerevealevent-interface>
#[dom_struct]
pub(crate) struct PageRevealEvent {
    event: Event,
    view_transition: Option<Dom<ViewTransition>>,
}

impl PageRevealEvent {
    fn new_inherited(view_transition: Option<&ViewTransition>) -> PageRevealEvent {
        PageRevealEvent {
            event: Event::new_inherited(),
            view_transition: view_transition.map(Dom::from_ref),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        view_transition: Option<&ViewTransition>,
    ) -> DomRoot<PageRevealEvent> {
        Self::new_with_proto(cx, window, None, type_, bubbles, cancelable, view_transition)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        view_transition: Option<&ViewTransition>,
    ) -> DomRoot<PageRevealEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(PageRevealEvent::new_inherited(view_transition)),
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

impl PageRevealEventMethods<crate::DomTypeHolder> for PageRevealEvent {
    /// <https://html.spec.whatwg.org/multipage/#pagerevealevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &PageRevealEventBinding::PageRevealEventInit,
    ) -> DomRoot<PageRevealEvent> {
        PageRevealEvent::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
            init.viewTransition.as_deref(),
        )
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pagerevealevent-viewtransition>
    fn GetViewTransition(&self) -> Option<DomRoot<ViewTransition>> {
        self.view_transition.as_ref().map(|s| DomRoot::from_ref(&**s))
    }
}
