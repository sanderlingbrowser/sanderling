/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_media::StreamTrack;
use script_bindings::reflector::reflect_weak_referenceable_dom_object;

use crate::dom::bindings::codegen::Bindings::CanvasCaptureMediaStreamTrackBinding::CanvasCaptureMediaStreamTrackMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlcanvaselement::HTMLCanvasElement;
use crate::dom::mediastreamtrack::MediaStreamTrack;

/// <https://w3c.github.io/mediacapture-fromelement/#the-canvascapturemediastreamtrack>
#[dom_struct]
pub(crate) struct CanvasCaptureMediaStreamTrack {
    track: MediaStreamTrack,
    canvas: Dom<HTMLCanvasElement>,
    /// Which of its streams it is. Clones have the same.
    capture: u32,
}

impl CanvasCaptureMediaStreamTrack {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        track: StreamTrack,
        canvas: &HTMLCanvasElement,
        capture: u32,
    ) -> DomRoot<CanvasCaptureMediaStreamTrack> {
        MediaStreamTrack::tell_when_ended(global, &track);
        let track = CanvasCaptureMediaStreamTrack {
            track: MediaStreamTrack::new_inherited(track, Default::default()),
            canvas: Dom::from_ref(canvas),
            capture,
        };
        let this = reflect_weak_referenceable_dom_object(cx, Rc::new(track), global);
        this.track.register(global);
        this
    }

    pub(crate) fn canvas(&self) -> &HTMLCanvasElement {
        &self.canvas
    }

    pub(crate) fn capture(&self) -> u32 {
        self.capture
    }
}

impl CanvasCaptureMediaStreamTrackMethods<crate::DomTypeHolder> for CanvasCaptureMediaStreamTrack {
    /// <https://w3c.github.io/mediacapture-fromelement/#dom-canvascapturemediastreamtrack-canvas>
    fn Canvas(&self) -> DomRoot<HTMLCanvasElement> {
        DomRoot::from_ref(&self.canvas)
    }

    /// <https://w3c.github.io/mediacapture-fromelement/#dom-canvascapturemediastreamtrack-requestframe>
    fn RequestFrame(&self) {
        if !self.upcast::<MediaStreamTrack>().has_ended() {
            self.canvas.request_frame(self.capture);
        }
    }
}
