/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::csstransition::CSSTransition;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::Bindings::TransitionEventBinding::{
    TransitionEventInit, TransitionEventMethods,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct TransitionEvent {
    event: Event,
    #[no_trace]
    property_name: Atom,
    elapsed_time: Finite<f32>,
    pseudo_element: TracedDOMString,
    animation: MutNullableDom<CSSTransition>,
    /// Sanderling: which animation of the stylesheets this is about. Scripts seldom ask for it, so
    /// the object for it is only made then.
    id_in_style: Cell<Option<u64>>,
}

impl TransitionEvent {
    fn new_inherited(init: &TransitionEventInit) -> TransitionEvent {
        TransitionEvent {
            event: Event::new_inherited(),
            property_name: Atom::from(init.propertyName.clone()),
            elapsed_time: init.elapsedTime,
            pseudo_element: init.pseudoElement.clone().traced(),
            animation: MutNullableDom::new(init.animation.as_deref()),
            id_in_style: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        type_: Atom,
        init: &TransitionEventInit,
    ) -> DomRoot<TransitionEvent> {
        Self::new_with_proto(cx, window, None, type_, init)
    }

    pub(crate) fn set_id_in_style(&self, id: u64) {
        self.id_in_style.set(Some(id));
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        init: &TransitionEventInit,
    ) -> DomRoot<TransitionEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(TransitionEvent::new_inherited(init)),
            window,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, init.parent.bubbles, init.parent.cancelable);
        }
        ev
    }
}

impl TransitionEventMethods<crate::DomTypeHolder> for TransitionEvent {
    /// <https://drafts.csswg.org/css-transitions/#dom-transitionevent-transitionevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &TransitionEventInit,
    ) -> Fallible<DomRoot<TransitionEvent>> {
        Ok(TransitionEvent::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            init,
        ))
    }

    /// <https://drafts.csswg.org/css-transitions/#Events-TransitionEvent-propertyName>
    fn PropertyName(&self) -> DOMString {
        TracedDOMString::from(self.property_name.clone()).root()
    }

    /// <https://drafts.csswg.org/css-transitions/#Events-TransitionEvent-elapsedTime>
    fn ElapsedTime(&self) -> Finite<f32> {
        self.elapsed_time
    }

    /// <https://drafts.csswg.org/css-transitions/#Events-TransitionEvent-pseudoElement>
    fn PseudoElement(&self) -> DOMString {
        self.pseudo_element.clone().root()
    }

    /// <https://drafts.csswg.org/css-transitions-2/#dom-transitionevent-animation>
    fn GetAnimation(&self, cx: &mut JSContext) -> Option<DomRoot<CSSTransition>> {
        if self.animation.get().is_none() &&
            let Some(id) = self.id_in_style.get() &&
            let Some(target) = self.upcast::<Event>().GetTarget()
        {
            let document = self.global().as_window().Document();
            let animation = document.animation_of_event(cx, &target, id);
            self.animation
                .set(animation.and_then(DomRoot::downcast).as_deref());
        }
        self.animation.get()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
