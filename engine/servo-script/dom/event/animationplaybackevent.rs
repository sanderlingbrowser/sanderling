/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::AnimationPlaybackEventBinding::{
    AnimationPlaybackEventInit, AnimationPlaybackEventMethods,
};
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::event::Event;
use crate::dom::window::Window;

/// Sanderling: a number of milliseconds, or the percentage of a timeline that follows scrolling.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum EventTime {
    None,
    Milliseconds(Finite<f64>),
    Value(Dom<CSSNumericValue>),
}

impl EventTime {
    fn new(value: &Option<DoubleOrCSSNumericValue>) -> Self {
        match value {
            None => Self::None,
            Some(DoubleOrCSSNumericValue::Double(time)) => Self::Milliseconds(*time),
            Some(DoubleOrCSSNumericValue::CSSNumericValue(value)) => {
                Self::Value(Dom::from_ref(value))
            },
        }
    }

    fn get(&self) -> Option<DoubleOrCSSNumericValue> {
        match self {
            Self::None => None,
            Self::Milliseconds(time) => Some(DoubleOrCSSNumericValue::Double(*time)),
            Self::Value(value) => Some(DoubleOrCSSNumericValue::CSSNumericValue(value.as_rooted())),
        }
    }
}

/// <https://drafts.csswg.org/web-animations-1/#animationplaybackevent>
#[dom_struct]
pub(crate) struct AnimationPlaybackEvent {
    event: Event,
    current_time: EventTime,
    timeline_time: EventTime,
}

impl AnimationPlaybackEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        init: &AnimationPlaybackEventInit,
    ) -> DomRoot<AnimationPlaybackEvent> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(AnimationPlaybackEvent {
                event: Event::new_inherited(),
                current_time: EventTime::new(&init.currentTime),
                timeline_time: EventTime::new(&init.timelineTime),
            }),
            window,
            proto,
        );
        event
            .upcast::<Event>()
            .init_event(type_, init.parent.bubbles, init.parent.cancelable);
        event
    }
}

impl AnimationPlaybackEventMethods<crate::DomTypeHolder> for AnimationPlaybackEvent {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationplaybackevent-animationplaybackevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &AnimationPlaybackEventInit,
    ) -> DomRoot<AnimationPlaybackEvent> {
        AnimationPlaybackEvent::new(cx, window, proto, Atom::from(type_), init)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationplaybackevent-currenttime>
    fn GetCurrentTime(&self, _: &mut JSContext) -> Option<DoubleOrCSSNumericValue> {
        self.current_time.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationplaybackevent-timelinetime>
    fn GetTimelineTime(&self, _: &mut JSContext) -> Option<DoubleOrCSSNumericValue> {
        self.timeline_time.get()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
