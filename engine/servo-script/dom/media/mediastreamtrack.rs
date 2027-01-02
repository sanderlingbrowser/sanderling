/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dom_struct::dom_struct;
use js::realm::CurrentRealm;
use embedder_traits::capture::{AudioWish, CaptureSettings, Constraint, VideoWish};
use sanderling_media::{Hint, StreamTrack};
use script_bindings::reflector::reflect_weak_referenceable_dom_object;
use script_bindings::weakref::WeakRef;
use servo_media::streams::MediaStreamType;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaDevicesBinding::{
    ConstrainBooleanParameters, ConstrainDOMStringParameters, ConstrainDoubleRange,
    ConstrainULongRange, DoubleRange, MediaTrackConstraintSet, MediaTrackConstraints, ULongRange,
};
use crate::dom::bindings::codegen::Bindings::MediaStreamTrackBinding::{
    MediaStreamTrackMethods, MediaStreamTrackState, MediaTrackCapabilities, MediaTrackSettings,
};
use crate::dom::bindings::codegen::UnionTypes::{
    BooleanOrConstrainBooleanParameters, ClampedUnsignedLongOrConstrainULongRange,
    DoubleOrConstrainDoubleRange, StringOrStringSequence,
    StringOrStringSequenceOrConstrainDOMStringParameters,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::canvascapturemediastreamtrack::CanvasCaptureMediaStreamTrack;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;
use crate::dom::window::Window;

/// What the page asked for when it got the track.
#[derive(Clone, Debug, Default, MallocSizeOf)]
pub(crate) struct Wishes {
    pub(crate) audio: Option<AudioWish>,
    pub(crate) video: Option<VideoWish>,
}

/// Sanderling: what it stands for is in `sanderling_media::StreamTrack`, which goes on in other
/// threads. This is only its object for the page.
#[dom_struct]
pub(crate) struct MediaStreamTrack {
    eventtarget: EventTarget,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    track: StreamTrack,
    #[no_trace]
    settings: RefCell<CaptureSettings>,
    #[no_trace]
    wishes: RefCell<Wishes>,
    muted: Cell<bool>,
    hint: RefCell<String>,
}

/// Of the window. A weak reference has to know the class of the object itself.
#[derive(JSTraceable)]
pub(crate) enum TrackWeakRef {
    Any(WeakRef<MediaStreamTrack>),
    OfCanvas(WeakRef<CanvasCaptureMediaStreamTrack>),
}

impl TrackWeakRef {
    fn new(track: &MediaStreamTrack) -> Self {
        match track.downcast::<CanvasCaptureMediaStreamTrack>() {
            Some(track) => Self::OfCanvas(WeakRef::new(track)),
            None => Self::Any(WeakRef::new(track)),
        }
    }

    pub(crate) fn root(&self) -> Option<DomRoot<MediaStreamTrack>> {
        match self {
            Self::Any(track) => track.root(),
            Self::OfCanvas(track) => track.root().map(DomRoot::upcast),
        }
    }
}

impl MediaStreamTrack {
    /// `settings` are what is known about the source. Only the label matters if it is no device.
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        track: StreamTrack,
        settings: CaptureSettings,
    ) -> DomRoot<MediaStreamTrack> {
        if settings.surface.is_some() && track.hint() == Hint::None {
            track.set_hint(Hint::Detail);
        }
        Self::tell_when_ended(global, &track);
        let this = Rc::new(Self::new_inherited(track, settings));
        let this = reflect_weak_referenceable_dom_object(cx, this, global);
        this.register(global);
        this
    }

    /// Of a page, before there is an object for the track.
    pub(crate) fn tell_when_ended(global: &GlobalScope, track: &StreamTrack) {
        if let Some(window) = global.downcast::<Window>() {
            let trusted = Trusted::new(window);
            let id = track.id();
            let task_source = global.task_manager().media_element_task_source().to_sendable();
            track.on_ended(move || {
                task_source.queue(task!(stream_track_ended: move |cx| {
                    let window = trusted.root();
                    if let Some(track) = window.stream_track(&id) {
                        window.forget_stream_track(&track);
                        track.upcast::<EventTarget>().fire_event(cx, atom!("ended"));
                    }
                }));
            });
        }
    }

    pub(crate) fn new_inherited(track: StreamTrack, settings: CaptureSettings) -> MediaStreamTrack {
        MediaStreamTrack {
            eventtarget: EventTarget::new_inherited(),
            track,
            settings: RefCell::new(settings),
            wishes: Default::default(),
            muted: Cell::new(false),
            hint: Default::default(),
        }
    }

    /// Lets the window find it.
    pub(crate) fn register(&self, global: &GlobalScope) {
        if let Some(window) = global.downcast::<Window>() {
            window.add_stream_track(TrackWeakRef::new(self));
        }
    }

    /// Somebody listens to it. They hear that it has ended also if the page has only given them
    /// the listener, and not kept the track, as in Chrome.
    pub(crate) fn note_listener(&self, event: &Atom) {
        if matches!(&**event, "ended" | "mute" | "unmute") &&
            !self.has_ended() &&
            let Some(window) = self.global().downcast::<Window>()
        {
            window.keep_stream_track(self);
        }
    }

    /// Whether a camera, a microphone or a screen is behind it.
    pub(crate) fn is_of_device(&self) -> bool {
        let settings = self.settings.borrow();
        !settings.device.is_empty() || settings.surface.is_some()
    }

    pub(crate) fn stream_track(&self) -> &StreamTrack {
        &self.track
    }

    pub(crate) fn ty(&self) -> MediaStreamType {
        self.track.kind()
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.track.has_ended()
    }

    pub(crate) fn set_wishes(&self, wishes: Wishes) {
        *self.wishes.borrow_mut() = wishes;
    }

    /// Tells the page if it is news. Tracks of a call are muted until something comes.
    pub(crate) fn set_muted(&self, cx: &mut js::context::JSContext, muted: bool) {
        if self.muted.replace(muted) != muted && !self.has_ended() {
            let name = if muted { "mute" } else { "unmute" };
            self.upcast::<EventTarget>().fire_event(cx, Atom::from(name));
        }
    }

    /// Without an event, for a track that the page does not have yet.
    pub(crate) fn start_muted(&self) {
        self.muted.set(true);
    }
}

fn number(wish: &Constraint<u32>) -> Option<ClampedUnsignedLongOrConstrainULongRange> {
    let mut range = ConstrainULongRange::empty();
    range.parent.min = wish.min;
    range.parent.max = wish.max;
    range.exact = wish.exact;
    range.ideal = wish.ideal;
    (*wish != Default::default())
        .then_some(ClampedUnsignedLongOrConstrainULongRange::ConstrainULongRange(range))
}

fn double(wish: &Constraint<f64>) -> Option<DoubleOrConstrainDoubleRange> {
    let mut range = ConstrainDoubleRange::empty();
    range.parent.min = wish.min.and_then(Finite::new);
    range.parent.max = wish.max.and_then(Finite::new);
    range.exact = wish.exact.and_then(Finite::new);
    range.ideal = wish.ideal.and_then(Finite::new);
    (*wish != Default::default())
        .then_some(DoubleOrConstrainDoubleRange::ConstrainDoubleRange(range))
}

fn boolean(wish: &Constraint<bool>) -> Option<BooleanOrConstrainBooleanParameters> {
    let mut either = ConstrainBooleanParameters::empty();
    either.exact = wish.exact;
    either.ideal = wish.ideal;
    (*wish != Default::default())
        .then_some(BooleanOrConstrainBooleanParameters::ConstrainBooleanParameters(either))
}

fn text(
    exact: &[String],
    ideal: &[String],
) -> Option<StringOrStringSequenceOrConstrainDOMStringParameters> {
    let list = |texts: &[String]| {
        let texts = texts.iter().map(|text| DOMString::from(text.as_str()));
        (texts.len() > 0).then(|| StringOrStringSequence::StringSequence(texts.collect()))
    };
    let mut names = ConstrainDOMStringParameters::empty();
    names.exact = list(exact);
    names.ideal = list(ideal);
    (names.exact.is_some() || names.ideal.is_some()).then_some(
        StringOrStringSequenceOrConstrainDOMStringParameters::ConstrainDOMStringParameters(names),
    )
}

fn named(name: &str) -> Option<DOMString> {
    (!name.is_empty()).then(|| DOMString::from(name))
}

impl MediaStreamTrackMethods<crate::DomTypeHolder> for MediaStreamTrack {
    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-kind>
    fn Kind(&self) -> DOMString {
        match self.ty() {
            MediaStreamType::Video => DOMString::from_static("video"),
            MediaStreamType::Audio => DOMString::from_static("audio"),
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-id>
    fn Id(&self) -> DOMString {
        self.track.id().id().to_string().into()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-label>
    fn Label(&self) -> DOMString {
        self.settings.borrow().label.as_str().into()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-enabled>
    fn Enabled(&self) -> bool {
        self.track.is_enabled()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-enabled>
    fn SetEnabled(&self, enabled: bool) {
        self.track.set_enabled(enabled);
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-muted>
    fn Muted(&self) -> bool {
        self.muted.get()
    }

    event_handler!(mute, GetOnmute, SetOnmute);
    event_handler!(unmute, GetOnunmute, SetOnunmute);
    event_handler!(ended, GetOnended, SetOnended);

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-readystate>
    fn ReadyState(&self) -> MediaStreamTrackState {
        match self.has_ended() {
            true => MediaStreamTrackState::Ended,
            false => MediaStreamTrackState::Live,
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-clone>
    fn Clone(&self, cx: &mut js::context::JSContext) -> DomRoot<MediaStreamTrack> {
        let settings = self.settings.borrow().clone();
        let global = self.global();
        let other = match self.downcast::<CanvasCaptureMediaStreamTrack>() {
            Some(of_canvas) => DomRoot::upcast(CanvasCaptureMediaStreamTrack::new(
                cx,
                &global,
                self.track.another(),
                of_canvas.canvas(),
                of_canvas.capture(),
            )),
            None => MediaStreamTrack::new(cx, &global, self.track.another(), settings),
        };
        other.set_wishes(self.wishes.borrow().clone());
        other.muted.set(self.muted.get());
        *other.hint.borrow_mut() = self.hint.borrow().clone();
        other
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-stop>
    fn Stop(&self) {
        self.track.stop();
        // No event follows.
        if let Some(window) = self.global().downcast::<Window>() {
            window.forget_stream_track(self);
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-getcapabilities>
    fn GetCapabilities(&self) -> MediaTrackCapabilities {
        let settings = self.settings.borrow();
        let mut found = MediaTrackCapabilities::empty();
        if settings.width > 0 {
            let up_to = |most: u32| {
                let mut range = ULongRange::empty();
                range.min = Some(1);
                range.max = Some(most);
                range
            };
            found.width = Some(up_to(settings.width));
            found.height = Some(up_to(settings.height));
            let mut rate = DoubleRange::empty();
            rate.min = Finite::new(0.0);
            rate.max = Finite::new(settings.frame_rate);
            found.frameRate = Some(rate);
        }
        if settings.channels > 0 && !settings.device.is_empty() {
            found.echoCancellation = Some(vec![true, false]);
            found.autoGainControl = Some(vec![true, false]);
            found.noiseSuppression = Some(vec![true, false]);
        }
        found.deviceId = named(&settings.device);
        found.groupId = named(&settings.group);
        found.displaySurface = settings.surface.as_deref().map(DOMString::from);
        found
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-getconstraints>
    fn GetConstraints(&self) -> MediaTrackConstraints {
        let wishes = self.wishes.borrow();
        let mut found = MediaTrackConstraintSet::empty();
        if let Some(video) = &wishes.video {
            found.width = number(&video.width);
            found.height = number(&video.height);
            found.aspectRatio = double(&video.aspect_ratio);
            found.frameRate = double(&video.frame_rate);
            found.deviceId = text(&video.device.exact, &video.device.ideal);
            found.facingMode =
                text(video.facing.exact.as_slice(), video.facing.ideal.as_slice());
        }
        if let Some(audio) = &wishes.audio {
            found.echoCancellation = boolean(&audio.echo_cancellation);
            found.noiseSuppression = boolean(&audio.noise_suppression);
            found.autoGainControl = boolean(&audio.auto_gain);
            found.deviceId = text(&audio.device.exact, &audio.device.ideal);
        }
        let mut constraints = MediaTrackConstraints::empty();
        constraints.parent = found;
        constraints
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-getsettings>
    fn GetSettings(&self) -> MediaTrackSettings {
        let settings = self.settings.borrow();
        let mut found = MediaTrackSettings::empty();
        // A window that is shared can change its size.
        let size = self.track.size().or((settings.width > 0).then_some((settings.width, settings.height)));
        if let Some((width, height)) = size {
            found.width = Some(width);
            found.height = Some(height);
            found.aspectRatio = Finite::new(f64::from(width) / f64::from(height.max(1)));
        }
        if settings.frame_rate > 0.0 {
            found.frameRate = Finite::new(settings.frame_rate);
        }
        if settings.channels > 0 {
            found.channelCount = Some(settings.channels);
            found.sampleRate = Some(48_000);
            found.sampleSize = Some(16);
            found.echoCancellation = Some(settings.echo_cancellation);
            found.noiseSuppression = Some(settings.noise_suppression);
            found.autoGainControl = Some(settings.auto_gain);
        }
        found.deviceId = named(&settings.device);
        found.groupId = named(&settings.group);
        if let Some(surface) = &settings.surface {
            found.displaySurface = Some(surface.as_str().into());
            found.logicalSurface = Some(false);
            found.cursor = Some(DOMString::from_static("always"));
        }
        found
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-applyconstraints>
    ///
    /// The device keeps its mode: whoever uses the pictures scales them. What a page must have is
    /// refused if it is not so already.
    fn ApplyConstraints(
        &self,
        cx: &mut CurrentRealm,
        constraints: &MediaTrackConstraints,
    ) -> crate::dom::promise::RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let mut wishes = Wishes::default();
        match self.ty() {
            MediaStreamType::Video => wishes.video = Some(super::capturing::video_wish(constraints)),
            MediaStreamType::Audio => wishes.audio = Some(super::capturing::audio_wish(constraints)),
        }
        match super::capturing::unfulfilled(&self.settings.borrow(), &wishes) {
            Some(name) if !self.has_ended() => {
                let error = super::overconstrainederror::OverconstrainedError::new(
                    cx,
                    &self.global(),
                    name,
                    "The device cannot do this",
                );
                promise.reject_native(cx, &error);
            },
            _ => {
                self.set_wishes(wishes);
                promise.resolve_native(cx, &());
            },
        }
        promise
    }

    /// <https://www.w3.org/TR/mst-content-hint/#dom-mediastreamtrack-contenthint>
    fn ContentHint(&self) -> DOMString {
        self.hint.borrow().as_str().into()
    }

    /// <https://www.w3.org/TR/mst-content-hint/#dom-mediastreamtrack-contenthint>
    fn SetContentHint(&self, hint: DOMString) {
        let hint = hint.to_string();
        let known: &[&str] = match self.ty() {
            MediaStreamType::Video => &["", "motion", "detail", "text"],
            MediaStreamType::Audio => &["", "speech", "speech-recognition", "music"],
        };
        if known.contains(&&*hint) {
            self.track.set_hint(match &*hint {
                "motion" => Hint::Motion,
                "detail" | "text" => Hint::Detail,
                "speech" | "speech-recognition" => Hint::Speech,
                "music" => Hint::Music,
                // Sharp letters matter more than movement on a screen.
                _ if self.settings.borrow().surface.is_some() => Hint::Detail,
                _ => Hint::None,
            });
            *self.hint.borrow_mut() = hint;
        }
    }
}
