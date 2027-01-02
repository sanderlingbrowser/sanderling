/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::codegen::Bindings::MediaStreamEventBinding::{
    MediaStreamEventInit, MediaStreamEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::mediastream::MediaStream;
use crate::dom::window::Window;

/// What `onaddstream` and `onremovestream` get.
#[dom_struct]
pub(crate) struct MediaStreamEvent {
    event: Event,
    stream: Option<Dom<MediaStream>>,
}

impl MediaStreamEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: Atom,
        stream: Option<&MediaStream>,
    ) -> DomRoot<MediaStreamEvent> {
        let event = Box::new(MediaStreamEvent {
            event: Event::new_inherited(),
            stream: stream.map(Dom::from_ref),
        });
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        event.upcast::<Event>().init_event(name, false, false);
        event
    }
}

impl MediaStreamEventMethods<crate::DomTypeHolder> for MediaStreamEvent {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &MediaStreamEventInit,
    ) -> DomRoot<MediaStreamEvent> {
        let name = Atom::from(name);
        let event = Self::new(cx, window, proto, name.clone(), init.stream.as_deref());
        let parent = &init.parent;
        event.upcast::<Event>().init_event(name, parent.bubbles, parent.cancelable);
        event
    }

    fn GetStream(&self) -> Option<DomRoot<MediaStream>> {
        self.stream.as_deref().map(DomRoot::from_ref)
    }

    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
