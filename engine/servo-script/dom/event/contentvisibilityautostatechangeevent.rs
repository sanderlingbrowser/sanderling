/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ContentVisibilityAutoStateChangeEventBinding::{
    ContentVisibilityAutoStateChangeEventInit, ContentVisibilityAutoStateChangeEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/css-contain-2/#content-visibility-auto-state-change>
#[dom_struct]
pub(crate) struct ContentVisibilityAutoStateChangeEvent {
    event: Event,
    skipped: bool,
}

impl ContentVisibilityAutoStateChangeEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        skipped: bool,
    ) -> DomRoot<ContentVisibilityAutoStateChangeEvent> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(ContentVisibilityAutoStateChangeEvent {
                event: Event::new_inherited(),
                skipped,
            }),
            window,
            proto,
        );
        event
            .upcast::<Event>()
            .init_event(type_, bubbles, cancelable);
        event
    }
}

impl ContentVisibilityAutoStateChangeEventMethods<crate::DomTypeHolder> for ContentVisibilityAutoStateChangeEvent {
    /// <https://drafts.csswg.org/css-contain-2/#content-visibility-auto-state-change>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ContentVisibilityAutoStateChangeEventInit,
    ) -> DomRoot<ContentVisibilityAutoStateChangeEvent> {
        ContentVisibilityAutoStateChangeEvent::new(
            cx,
            window,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
            init.skipped,
        )
    }

    /// <https://drafts.csswg.org/css-contain-2/#dom-contentvisibilityautostatechangeevent-skipped>
    fn Skipped(&self) -> bool {
        self.skipped
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
