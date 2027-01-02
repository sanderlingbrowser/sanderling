/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::PictureInPictureEventBinding::{
    PictureInPictureEventInit, PictureInPictureEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::media::pictureinpicturewindow::PictureInPictureWindow;
use crate::dom::window::Window;

/// Added for Sanderling: <https://w3c.github.io/picture-in-picture/#event-types>
#[dom_struct]
pub(crate) struct PictureInPictureEvent {
    event: Event,
    small_window: Dom<PictureInPictureWindow>,
}

impl PictureInPictureEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        (bubbles, cancelable): (bool, bool),
        small_window: &PictureInPictureWindow,
    ) -> DomRoot<Self> {
        let event = Box::new(Self {
            event: Event::new_inherited(),
            small_window: Dom::from_ref(small_window),
        });
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        event.upcast::<Event>().init_event(type_, bubbles, cancelable);
        event
    }
}

impl PictureInPictureEventMethods<crate::DomTypeHolder> for PictureInPictureEvent {
    /// <https://w3c.github.io/picture-in-picture/#dom-pictureinpictureevent-pictureinpictureevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &PictureInPictureEventInit,
    ) -> DomRoot<Self> {
        let flags = (init.parent.bubbles, init.parent.cancelable);
        Self::new(cx, window, proto, Atom::from(type_), flags, &init.pictureInPictureWindow)
    }

    /// <https://w3c.github.io/picture-in-picture/#dom-pictureinpictureevent-pictureinpicturewindow>
    fn PictureInPictureWindow(&self) -> DomRoot<PictureInPictureWindow> {
        self.small_window.as_rooted()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
