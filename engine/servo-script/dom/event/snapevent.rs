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
use crate::dom::bindings::codegen::Bindings::SnapEventBinding::{SnapEventInit, SnapEventMethods};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::node::Node;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/css-scroll-snap-2/#snapevent-interface>
#[dom_struct]
pub(crate) struct SnapEvent {
    event: Event,
    snap_target_block: Option<Dom<Node>>,
    snap_target_inline: Option<Dom<Node>>,
}

impl SnapEvent {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        block: Option<&Node>,
        inline: Option<&Node>,
    ) -> DomRoot<SnapEvent> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(SnapEvent {
                event: Event::new_inherited(),
                snap_target_block: block.map(Dom::from_ref),
                snap_target_inline: inline.map(Dom::from_ref),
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

impl SnapEventMethods<crate::DomTypeHolder> for SnapEvent {
    /// <https://drafts.csswg.org/css-scroll-snap-2/#snapevent-interface>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &SnapEventInit,
    ) -> DomRoot<SnapEvent> {
        SnapEvent::new(
            cx,
            window,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
            init.snapTargetBlock.as_deref(),
            init.snapTargetInline.as_deref(),
        )
    }

    /// <https://drafts.csswg.org/css-scroll-snap-2/#dom-snapevent-snaptargetblock>
    fn GetSnapTargetBlock(&self) -> Option<DomRoot<Node>> {
        self.snap_target_block.as_ref().map(|node| node.as_rooted())
    }

    /// <https://drafts.csswg.org/css-scroll-snap-2/#dom-snapevent-snaptargetinline>
    fn GetSnapTargetInline(&self) -> Option<DomRoot<Node>> {
        self.snap_target_inline
            .as_ref()
            .map(|node| node.as_rooted())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
