/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::domstring::TracedDOMString;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ToggleEventBinding;
use crate::dom::bindings::codegen::Bindings::ToggleEventBinding::ToggleEventMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::node::Node;
use crate::dom::types::Window;

/// Added for Sanderling: a <https://html.spec.whatwg.org/multipage/#toggle-task-tracker>. The tasks
/// have numbers, and only the last one counts, as a task cannot leave its queue.
#[derive(Default, JSTraceable, MallocSizeOf)]
pub(crate) struct ToggleTaskTracker {
    number: Cell<u32>,
    /// Whether the element was open before the first change that no event has told of yet.
    was_open: Cell<Option<bool>>,
}

impl ToggleTaskTracker {
    /// Notes a change. Gives the number of its task and the old state for its event.
    pub(crate) fn track(&self, old_state: &'static str) -> (u32, &'static str) {
        let was_open = self.was_open.get().unwrap_or(old_state == "open");
        self.was_open.set(Some(was_open));
        self.number.set(self.number.get().wrapping_add(1));
        (self.number.get(), if was_open { "open" } else { "closed" })
    }

    /// Whether the task with this number still has to tell of the change.
    pub(crate) fn finish(&self, number: u32) -> bool {
        let is_last = self.number.get() == number;
        if is_last {
            self.was_open.set(None);
        }
        is_last
    }
}

#[dom_struct]
pub(crate) struct ToggleEvent {
    event: Event,
    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-oldstate>
    old_state: TracedDOMString,
    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-newstate>
    new_state: TracedDOMString,
    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-source>
    source: Option<Dom<Element>>,
}

impl ToggleEvent {
    pub(crate) fn new_inherited(
        old_state: DOMString,
        new_state: DOMString,
        source: Option<&Element>,
    ) -> ToggleEvent {
        ToggleEvent {
            event: Event::new_inherited(),
            old_state: old_state.traced(),
            new_state: new_state.traced(),
            source: source.map(Dom::from_ref),
        }
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        type_: Atom,
        bubbles: EventBubbles,
        cancelable: EventCancelable,
        old_state: DOMString,
        new_state: DOMString,
        source: Option<&Element>,
    ) -> DomRoot<ToggleEvent> {
        Self::new_with_proto(
            cx, window, None, type_, bubbles, cancelable, old_state, new_state, source,
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: EventBubbles,
        cancelable: EventCancelable,
        old_state: DOMString,
        new_state: DOMString,
        source: Option<&Element>,
    ) -> DomRoot<ToggleEvent> {
        let event = Box::new(ToggleEvent::new_inherited(old_state, new_state, source));
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        {
            let event = event.upcast::<Event>();
            event.init_event(type_, bool::from(bubbles), bool::from(cancelable));
        }
        event
    }
}

impl ToggleEventMethods<crate::DomTypeHolder> for ToggleEvent {
    /// <https://html.spec.whatwg.org/multipage/#toggleevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,

        type_: DOMString,
        init: &ToggleEventBinding::ToggleEventInit,
    ) -> Fallible<DomRoot<ToggleEvent>> {
        let bubbles = EventBubbles::from(init.parent.bubbles);
        let cancelable = EventCancelable::from(init.parent.cancelable);
        Ok(ToggleEvent::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            bubbles,
            cancelable,
            init.oldState.clone(),
            init.newState.clone(),
            init.source.as_deref(),
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-oldstate>
    fn OldState(&self) -> DOMString {
        self.old_state.clone().root()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-newstate>
    fn NewState(&self) -> DOMString {
        self.new_state.clone().root()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-toggleevent-source>
    fn GetSource(&self) -> Option<DomRoot<Element>> {
        // The source getter steps are to return the result of retargeting source against this's currentTarget.
        let source = self.source.as_ref()?;

        if let Some(current_target) = self.event.GetCurrentTarget() {
            let retargeted = source.upcast::<EventTarget>().retarget(&current_target);
            return retargeted.downcast::<Element>().map(DomRoot::from_ref);
        }

        let document = source.upcast::<Node>().GetOwnerDocument().unwrap();
        let retargeted = source
            .upcast::<EventTarget>()
            .retarget(document.upcast::<EventTarget>());
        retargeted.downcast::<Element>().map(DomRoot::from_ref)
    }
}
