/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::rust::HandleObject;
use sanderling_media::Tracks;
use script_bindings::cell::{DomRefCell, Ref};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::streams::MediaStreamType;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaStreamBinding::MediaStreamMethods;
use crate::dom::bindings::codegen::Bindings::MediaStreamTrackBinding::MediaStreamTrackMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::media::mediastreamtrack::MediaStreamTrack;
use crate::dom::mediarecorder::MediaRecorder;
use crate::dom::mediastreamtrackevent::MediaStreamTrackEvent;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct MediaStream {
    eventtarget: EventTarget,
    tracks: DomRefCell<Vec<Dom<MediaStreamTrack>>>,
    /// The same for those who play or record it.
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    live: Tracks,
    /// Those that record it, and fail when a track comes or goes.
    recorders: DomRefCell<Vec<Dom<MediaRecorder>>>,
    id: String,
}

impl MediaStream {
    pub(crate) fn new_inherited() -> MediaStream {
        MediaStream {
            eventtarget: EventTarget::new_inherited(),
            tracks: DomRefCell::new(vec![]),
            live: Tracks::default(),
            recorders: DomRefCell::new(vec![]),
            id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
    ) -> DomRoot<MediaStream> {
        Self::new_with_proto(cx, global, None)
    }

    fn new_with_proto(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<MediaStream> {
        reflect_dom_object_with_proto(cx, Box::new(MediaStream::new_inherited()), global, proto)
    }

    /// Of a call: the other side has chosen the id.
    pub(crate) fn new_with_id(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        id: String,
    ) -> DomRoot<MediaStream> {
        let mut stream = MediaStream::new_inherited();
        stream.id = id;
        reflect_dom_object_with_proto(cx, Box::new(stream), global, None)
    }

    pub(crate) fn get_tracks(&self) -> Ref<'_, [Dom<MediaStreamTrack>]> {
        Ref::map(self.tracks.borrow(), |tracks| &**tracks)
    }

    pub(crate) fn live(&self) -> &Tracks {
        &self.live
    }

    pub(crate) fn add_recorder(&self, recorder: &MediaRecorder) {
        let mut recorders = self.recorders.borrow_mut();
        recorders.retain(|other| *other != recorder && other.is_active());
        recorders.push(Dom::from_ref(recorder));
    }

    fn tracks_changed(&self) {
        let tracks = self.tracks.borrow();
        self.live.set(tracks.iter().map(|track| track.stream_track().clone()).collect());
        drop(tracks);
        self.recorders.borrow_mut().retain(|recorder| recorder.tracks_changed());
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// As when the browser does it, and not the page: it is told.
    pub(crate) fn track_came(&self, cx: &mut js::context::JSContext, track: &MediaStreamTrack) {
        if !self.tracks.borrow().iter().any(|x| x == &track) {
            self.add_track(track);
            self.tell(cx, atom!("addtrack"), track);
        }
    }

    /// The same if one goes.
    pub(crate) fn track_went(&self, cx: &mut js::context::JSContext, track: &MediaStreamTrack) {
        if self.tracks.borrow().iter().any(|x| x == &track) {
            self.RemoveTrack(track);
            self.tell(cx, atom!("removetrack"), track);
        }
    }

    fn tell(&self, cx: &mut js::context::JSContext, name: Atom, track: &MediaStreamTrack) {
        if let Some(window) = self.global().downcast::<Window>() {
            let event = MediaStreamTrackEvent::new(cx, window, name, false, false, track);
            event.upcast::<Event>().fire(cx, self.upcast::<EventTarget>());
        }
    }

    pub(crate) fn add_track(&self, track: &MediaStreamTrack) {
        self.tracks.borrow_mut().push(Dom::from_ref(track));
        self.tracks_changed();
    }
}

impl MediaStreamMethods<crate::DomTypeHolder> for MediaStream {
    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor(
        cx: &mut js::context::JSContext,
        global: &Window,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<MediaStream>> {
        Ok(MediaStream::new_with_proto(cx, &global.global(), proto))
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor_(
        cx: &mut js::context::JSContext,
        _: &Window,
        proto: Option<HandleObject>,
        stream: &MediaStream,
    ) -> Fallible<DomRoot<MediaStream>> {
        let new = MediaStream::new_with_proto(cx, &stream.global(), proto);
        for track in stream.GetTracks() {
            new.add_track(&track);
        }
        Ok(new)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor__(
        cx: &mut js::context::JSContext,
        global: &Window,
        proto: Option<HandleObject>,
        tracks: Vec<DomRoot<MediaStreamTrack>>,
    ) -> Fallible<DomRoot<MediaStream>> {
        let new = MediaStream::new_with_proto(cx, &global.global(), proto);
        for track in tracks {
            // this is quadratic, but shouldn't matter much
            // if this becomes a problem we can use a hash map
            new.AddTrack(&track)
        }
        Ok(new)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-gettracks>
    fn GetTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-getaudiotracks>
    fn GetAudioTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .filter(|x| x.ty() == MediaStreamType::Audio)
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-getvideotracks>
    fn GetVideoTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .filter(|x| x.ty() == MediaStreamType::Video)
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-gettrackbyid>
    fn GetTrackById(&self, id: DOMString) -> Option<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .find(|x| x.Id() == id)
            .map(|x| DomRoot::from_ref(&**x))
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-addtrack>
    fn AddTrack(&self, track: &MediaStreamTrack) {
        let existing = self.tracks.borrow().iter().any(|x| x == &track);

        if existing {
            return;
        }
        self.add_track(track)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-removetrack>
    fn RemoveTrack(&self, track: &MediaStreamTrack) {
        let count = self.tracks.borrow().len();
        self.tracks.borrow_mut().retain(|x| *x != track);
        if self.tracks.borrow().len() != count {
            self.tracks_changed();
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-id>
    fn Id(&self) -> DOMString {
        self.id.as_str().into()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-active>
    fn Active(&self) -> bool {
        self.tracks.borrow().iter().any(|track| !track.has_ended())
    }

    event_handler!(addtrack, GetOnaddtrack, SetOnaddtrack);
    event_handler!(removetrack, GetOnremovetrack, SetOnremovetrack);

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-clone>
    fn Clone(&self, cx: &mut js::context::JSContext) -> DomRoot<MediaStream> {
        let new = MediaStream::new(cx, &self.global());
        for track in self.GetTracks() {
            new.add_track(&track.Clone(cx));
        }
        new
    }
}
