/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::time::Duration;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsval::UndefinedValue;
use js::rust::HandleObject;
use sanderling_media::{Recorded, Recording, RecordingSettings, StreamTrack};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::BlobImpl;
use servo_media::streams::MediaStreamType;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaRecorderBinding::{
    BitrateMode, MediaRecorderMethods, MediaRecorderOptions, RecordingState,
};
use crate::dom::bindings::codegen::Bindings::PerformanceBinding::PerformanceMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::blob::Blob;
use crate::dom::blobevent::BlobEvent;
use crate::dom::domexception::{DOMErrorName, DOMException};
use crate::dom::errorevent::ErrorEvent;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediastream::MediaStream;
use crate::dom::window::Window;

/// What a page asks for with a type such as `video/webm;codecs=vp8,opus`.
#[derive(Clone, Copy, PartialEq)]
struct Format {
    is_video: bool,
    /// Whether each of the two was named, if any was.
    codecs: Option<(bool, bool)>,
}

impl Format {
    /// None if it cannot be recorded.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(';').map(str::trim);
        let is_video = match &*parts.next()?.to_ascii_lowercase() {
            "video/webm" => true,
            "audio/webm" => false,
            _ => return None,
        };
        let mut codecs = None;
        for part in parts {
            let Some((name, value)) = part.split_once('=') else {
                continue;
            };
            if !name.trim().eq_ignore_ascii_case("codecs") {
                continue;
            }
            let value = value.trim().trim_matches(['"', '\'']);
            let (mut vp8, mut opus) = (false, false);
            for codec in value.split(',').map(str::trim) {
                match &*codec.to_ascii_lowercase() {
                    "vp8" | "vp8.0" if is_video => vp8 = true,
                    "opus" => opus = true,
                    "" => {},
                    _ => return None,
                }
            }
            codecs = (vp8 || opus).then_some((vp8, opus));
        }
        Some(Self { is_video, codecs })
    }
}

/// <https://w3c.github.io/mediacapture-record/#mediarecorder-api>
#[dom_struct]
pub(crate) struct MediaRecorder {
    eventtarget: EventTarget,
    stream: Dom<MediaStream>,
    /// What the page asked for, and later what it gets.
    mime_type: RefCell<String>,
    #[no_trace]
    #[ignore_malloc_size_of = "is small"]
    format: Option<Format>,
    state: Cell<RecordingState>,
    video_bitrate: Cell<u32>,
    audio_bitrate: Cell<u32>,
    constant_bitrate: Cell<bool>,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    recording: RefCell<Option<Recording>>,
    /// The ids of the tracks when it began. If others come, it fails.
    #[no_trace]
    #[ignore_malloc_size_of = "is small"]
    tracks: RefCell<Vec<servo_media::streams::MediaStreamId>>,
    /// Counts the recordings.
    generation: Cell<u32>,
    /// When it gave the first data.
    first_data: Cell<Option<f64>>,
}

/// As in Chrome.
const VIDEO_BITRATE: u32 = 2_500_000;
const AUDIO_BITRATE: u32 = 128_000;

impl MediaRecorder {
    fn fire(&self, cx: &mut JSContext, name: &'static str) {
        self.upcast::<EventTarget>().fire_event(cx, Atom::from(name));
    }

    /// Fires an event in a task of its own, as the standard wants for all that a page does.
    fn queue(&self, name: &'static str) {
        let this = Trusted::new(self);
        let global = self.global();
        let task_manager = global.task_manager();
        let task_source = task_manager.media_element_task_source();
        task_source.queue(task!(media_recorder_event: move |cx| {
            this.root().fire(cx, name);
        }));
    }

    /// Also of a recording that the page has stopped, after which it may have begun another one.
    fn heard(&self, cx: &mut JSContext, recorded: Recorded, generation: u32) {
        let is_over = |this: &Self| {
            if this.generation.get() == generation {
                this.recording.take();
                this.state.set(RecordingState::Inactive);
            }
        };
        let global = self.global();
        let window = global.as_window();
        match recorded {
            Recorded::Data(data) => {
                let kind = self.mime_type.borrow().clone();
                let blob = Blob::new(cx, &global, BlobImpl::new_from_bytes(data, kind));
                let now = *global.performance(cx).Now();
                let first = self.first_data.get().unwrap_or(now);
                self.first_data.set(Some(first));
                let name = Atom::from("dataavailable");
                let event = BlobEvent::new(cx, window, name, &blob, now - first);
                event.upcast::<Event>().fire(cx, self.upcast());
            },
            Recorded::Failed(reason) => {
                is_over(self);
                self.fail(cx, DOMErrorName::OperationError, reason);
            },
            Recorded::Stopped => {
                is_over(self);
                self.fire(cx, "stop");
            },
        }
    }

    fn fail(&self, cx: &mut JSContext, name: DOMErrorName, reason: String) {
        let global = self.global();
        let error = DOMException::new_with_custom_message(cx, &global, name, reason.clone());
        rooted!(&in(cx) let mut value = UndefinedValue());
        error.to_jsval(cx, value.handle_mut());
        let event = ErrorEvent::new(
            cx,
            &global,
            atom!("error"),
            EventBubbles::DoesNotBubble,
            EventCancelable::NotCancelable,
            reason.into(),
            DOMString::new(),
            0,
            0,
            value.handle(),
        );
        event.upcast::<Event>().fire(cx, self.upcast());
    }

    fn end(&self) {
        self.state.set(RecordingState::Inactive);
        if let Some(recording) = self.recording.take() {
            recording.stop();
        }
    }
}

impl MediaRecorderMethods<crate::DomTypeHolder> for MediaRecorder {
    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        stream: &MediaStream,
        options: &MediaRecorderOptions,
    ) -> Fallible<DomRoot<MediaRecorder>> {
        let mime_type = options.mimeType.to_string();
        let format = Format::parse(&mime_type);
        if !mime_type.is_empty() && format.is_none() {
            return Err(Error::NotSupported(Some(format!("Cannot record {mime_type}"))));
        }
        let (mut video, mut audio) = (VIDEO_BITRATE, AUDIO_BITRATE);
        if let Some(both) = options.bitsPerSecond {
            // Sound needs less, and gets a tenth of a low rate.
            audio = (both / 10).clamp(6_000, AUDIO_BITRATE);
            video = both.saturating_sub(audio);
        }
        let recorder = MediaRecorder {
            eventtarget: EventTarget::new_inherited(),
            stream: Dom::from_ref(stream),
            mime_type: RefCell::new(mime_type),
            format,
            state: Cell::new(RecordingState::Inactive),
            video_bitrate: Cell::new(options.videoBitsPerSecond.unwrap_or(video).max(100_000)),
            audio_bitrate: Cell::new(
                options.audioBitsPerSecond.unwrap_or(audio).clamp(6_000, 510_000),
            ),
            constant_bitrate: Cell::new(options.audioBitrateMode == BitrateMode::Constant),
            recording: RefCell::new(None),
            tracks: RefCell::new(Vec::new()),
            generation: Cell::new(0),
            first_data: Cell::new(None),
        };
        Ok(reflect_dom_object_with_proto(cx, Box::new(recorder), window, proto))
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-stream>
    fn Stream(&self) -> DomRoot<MediaStream> {
        DomRoot::from_ref(&self.stream)
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-mimetype>
    fn MimeType(&self) -> DOMString {
        self.mime_type.borrow().as_str().into()
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-state>
    fn State(&self) -> RecordingState {
        self.state.get()
    }

    event_handler!(start, GetOnstart, SetOnstart);
    event_handler!(stop, GetOnstop, SetOnstop);
    event_handler!(dataavailable, GetOndataavailable, SetOndataavailable);
    event_handler!(pause, GetOnpause, SetOnpause);
    event_handler!(resume, GetOnresume, SetOnresume);
    event_handler!(error, GetOnerror, SetOnerror);

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-videobitspersecond>
    fn VideoBitsPerSecond(&self) -> u32 {
        self.video_bitrate.get()
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-audiobitspersecond>
    fn AudioBitsPerSecond(&self) -> u32 {
        self.audio_bitrate.get()
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-audiobitratemode>
    fn AudioBitrateMode(&self) -> BitrateMode {
        match self.constant_bitrate.get() {
            true => BitrateMode::Constant,
            false => BitrateMode::Variable,
        }
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-start>
    fn Start(&self, _: &mut JSContext, timeslice: Option<u32>) -> Fallible<()> {
        if self.state.get() != RecordingState::Inactive {
            return Err(Error::InvalidState(Some("It records already".into())));
        }
        let mut tracks: Vec<StreamTrack> = self.stream.live().get();
        *self.tracks.borrow_mut() = tracks.iter().map(|track| track.id()).collect();
        tracks.retain(|track| !track.has_ended());
        if tracks.is_empty() {
            return Err(Error::NotSupported(Some(
                "The stream has no track that is live".into(),
            )));
        }
        if let Some(format) = &self.format {
            let (video, audio) = format.codecs.unwrap_or((format.is_video, true));
            tracks.retain(|track| match track.kind() {
                MediaStreamType::Video => video,
                MediaStreamType::Audio => audio,
            });
        }
        let has = |kind| tracks.iter().any(|track| track.kind() == kind);
        let kind = match (has(MediaStreamType::Video), has(MediaStreamType::Audio)) {
            (true, true) => "video/webm;codecs=vp8,opus",
            (true, false) => "video/webm;codecs=vp8",
            (false, true) if self.format.is_some_and(|format| format.is_video) => {
                "video/webm;codecs=opus"
            },
            (false, true) => "audio/webm;codecs=opus",
            (false, false) => {
                return Err(Error::NotSupported(Some(
                    "None of the tracks can be recorded in this type".into(),
                )));
            },
        };
        let settings = RecordingSettings {
            video_bitrate: self.video_bitrate.get(),
            audio_bitrate: self.audio_bitrate.get(),
            // Shorter ones only cost time.
            timeslice: timeslice.map(|slice| Duration::from_millis(slice.max(10).into())),
        };
        let generation = self.generation.get().wrapping_add(1);
        // Keeps this object, and with it the event handlers, until the recording is over.
        let this = Trusted::new(self);
        let task_source = self.global().task_manager().media_element_task_source().to_sendable();
        let tell = move |recorded| {
            let this = this.clone();
            task_source.queue(task!(media_recorder_data: move |cx| {
                let this = this.root();
                this.heard(cx, recorded, generation);
            }));
        };
        self.first_data.set(None);
        self.generation.set(generation);
        let recording = Recording::start(&tracks, settings, tell);
        if recording.is_none() {
            return Err(Error::NotSupported(Some("Could not start to record".into())));
        }
        *self.mime_type.borrow_mut() = kind.to_owned();
        *self.recording.borrow_mut() = recording;
        self.state.set(RecordingState::Recording);
        self.stream.add_recorder(self);
        self.queue("start");
        Ok(())
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-stop>
    fn Stop(&self, _: &mut JSContext) {
        self.end();
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-pause>
    fn Pause(&self, _: &mut JSContext) -> Fallible<()> {
        match self.state.get() {
            RecordingState::Inactive => {
                return Err(Error::InvalidState(Some("It does not record".into())));
            },
            RecordingState::Paused => return Ok(()),
            RecordingState::Recording => {},
        }
        self.state.set(RecordingState::Paused);
        if let Some(recording) = &*self.recording.borrow() {
            recording.pause();
        }
        self.queue("pause");
        Ok(())
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-resume>
    fn Resume(&self, _: &mut JSContext) -> Fallible<()> {
        match self.state.get() {
            RecordingState::Inactive => {
                return Err(Error::InvalidState(Some("It does not record".into())));
            },
            RecordingState::Recording => return Ok(()),
            RecordingState::Paused => {},
        }
        self.state.set(RecordingState::Recording);
        if let Some(recording) = &*self.recording.borrow() {
            recording.resume();
        }
        self.queue("resume");
        Ok(())
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-requestdata>
    fn RequestData(&self, _: &mut JSContext) -> Fallible<()> {
        if self.state.get() == RecordingState::Inactive {
            return Err(Error::InvalidState(Some("It does not record".into())));
        }
        if let Some(recording) = &*self.recording.borrow() {
            recording.request();
        }
        Ok(())
    }

    /// <https://w3c.github.io/mediacapture-record/#dom-mediarecorder-istypesupported>
    fn IsTypeSupported(_: &Window, type_: DOMString) -> bool {
        let type_ = type_.to_string();
        type_.is_empty() || Format::parse(&type_).is_some()
    }
}

impl MediaRecorder {
    pub(crate) fn is_active(&self) -> bool {
        self.state.get() != RecordingState::Inactive
    }

    /// The page has added or removed a track. Returns whether it still records.
    pub(crate) fn tracks_changed(&self) -> bool {
        if self.state.get() == RecordingState::Inactive {
            return false;
        }
        let tracks: Vec<_> = self.stream.live().get().iter().map(|track| track.id()).collect();
        if *self.tracks.borrow() == tracks {
            return true;
        }
        self.end();
        let this = Trusted::new(self);
        let global = self.global();
        let task_manager = global.task_manager();
        let task_source = task_manager.media_element_task_source();
        task_source.queue(task!(media_recorder_error: move |cx| {
            let reason = "Tracks were added to or removed from the stream".to_owned();
            this.root().fail(cx, DOMErrorName::InvalidModificationError, reason);
        }));
        false
    }
}
