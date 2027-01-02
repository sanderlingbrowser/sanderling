/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationCurrentEntryChangeEventInit, NavigationCurrentEntryChangeEventMethods, NavigationType,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::window::Window;

/// Added for Sanderling:
/// <https://html.spec.whatwg.org/multipage/#navigationcurrententrychangeevent>
#[dom_struct]
pub(crate) struct NavigationCurrentEntryChangeEvent {
    event: Event,
    navigation_type: Option<NavigationType>,
    from: Dom<NavigationHistoryEntry>,
}

impl NavigationCurrentEntryChangeEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        (bubbles, cancelable): (bool, bool),
        navigation_type: Option<NavigationType>,
        from: &NavigationHistoryEntry,
    ) -> DomRoot<Self> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                navigation_type,
                from: Dom::from_ref(from),
            }),
            window,
            proto,
        );
        event.upcast::<Event>().init_event(type_, bubbles, cancelable);
        event
    }
}

impl NavigationCurrentEntryChangeEventMethods<crate::DomTypeHolder>
    for NavigationCurrentEntryChangeEvent
{
    /// <https://html.spec.whatwg.org/multipage/#navigationcurrententrychangeevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &NavigationCurrentEntryChangeEventInit,
    ) -> DomRoot<Self> {
        Self::new(
            cx,
            window,
            proto,
            Atom::from(type_),
            (init.parent.bubbles, init.parent.cancelable),
            init.navigationType,
            &init.from,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationcurrententrychangeevent-navigationtype>
    fn GetNavigationType(&self) -> Option<NavigationType> {
        self.navigation_type
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationcurrententrychangeevent-from>
    fn From(&self) -> DomRoot<NavigationHistoryEntry> {
        DomRoot::from_ref(&self.from)
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
