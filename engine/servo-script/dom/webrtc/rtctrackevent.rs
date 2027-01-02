/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::{HandleObject, MutableHandleValue};
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::codegen::Bindings::RTCTrackEventBinding::{
    RTCTrackEventInit, RTCTrackEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::frozenarray::CachedFrozenArray;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::rtcrtpreceiver::RTCRtpReceiver;
use crate::dom::rtcrtptransceiver::RTCRtpTransceiver;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCTrackEvent {
    event: Event,
    receiver: Dom<RTCRtpReceiver>,
    track: Dom<MediaStreamTrack>,
    streams: Vec<Dom<MediaStream>>,
    #[ignore_malloc_size_of = "mozjs"]
    frozen_streams: CachedFrozenArray,
    transceiver: Dom<RTCRtpTransceiver>,
}

impl RTCTrackEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: Atom,
        init: &RTCTrackEventInit,
    ) -> DomRoot<RTCTrackEvent> {
        let event = Box::new(RTCTrackEvent {
            event: Event::new_inherited(),
            receiver: Dom::from_ref(&*init.receiver),
            track: Dom::from_ref(&*init.track),
            streams: init.streams.iter().map(|stream| Dom::from_ref(&**stream)).collect(),
            frozen_streams: CachedFrozenArray::new(),
            transceiver: Dom::from_ref(&*init.transceiver),
        });
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        let parent = &init.parent;
        event.upcast::<Event>().init_event(name, parent.bubbles, parent.cancelable);
        event
    }
}

impl RTCTrackEventMethods<crate::DomTypeHolder> for RTCTrackEvent {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtctrackevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &RTCTrackEventInit,
    ) -> DomRoot<RTCTrackEvent> {
        Self::new(cx, window, proto, Atom::from(name), init)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtctrackevent-receiver>
    fn Receiver(&self) -> DomRoot<RTCRtpReceiver> {
        DomRoot::from_ref(&self.receiver)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtctrackevent-track>
    fn Track(&self) -> DomRoot<MediaStreamTrack> {
        DomRoot::from_ref(&self.track)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtctrackevent-streams>
    fn Streams(&self, cx: &mut JSContext, retval: MutableHandleValue) {
        let streams = || self.streams.iter().map(|stream| DomRoot::from_ref(&**stream)).collect();
        self.frozen_streams.get_or_init(cx, streams, retval);
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtctrackevent-transceiver>
    fn Transceiver(&self) -> DomRoot<RTCRtpTransceiver> {
        DomRoot::from_ref(&self.transceiver)
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
