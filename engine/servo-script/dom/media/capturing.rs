/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Cameras, microphones and screens for `getUserMedia()` and `getDisplayMedia()`. The browser
//! process asks the user and has the devices, see `embedder_traits::capture`.

use std::thread;

use embedder_traits::EmbedderMsg;
use embedder_traits::capture::{
    AudioWish, CaptureControl, CaptureError, CaptureKind, CaptureSettings, CaptureWish, Captured,
    CapturedTrack, Constraint, DeviceWish, VideoWish,
};
use js::context::JSContext;
use sanderling_media::capture::Surface;
use sanderling_media::{Frame, LiveSound, Picture, StreamTrack};
use servo_base::generic_channel::GenericCallback;
use servo_media::streams::MediaStreamType;

use crate::dom::bindings::codegen::Bindings::MediaDevicesBinding::MediaTrackConstraints;
use crate::dom::bindings::codegen::UnionTypes::{
    BooleanOrConstrainBooleanParameters, ClampedUnsignedLongOrConstrainULongRange,
    DoubleOrConstrainDoubleRange, StringOrStringSequence,
    StringOrStringSequenceOrConstrainDOMStringParameters,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamtrack::{MediaStreamTrack, Wishes};
use crate::dom::overconstrainederror::OverconstrainedError;
use crate::dom::promise::RootedPromise;
use crate::dom::window::Window;

type Number = ClampedUnsignedLongOrConstrainULongRange;
type Double = DoubleOrConstrainDoubleRange;
type Boolean = BooleanOrConstrainBooleanParameters;
type Text = StringOrStringSequenceOrConstrainDOMStringParameters;

fn number(wish: &Option<Number>) -> Constraint<u32> {
    match wish {
        None => Constraint::default(),
        Some(Number::ClampedUnsignedLong(ideal)) => {
            Constraint { ideal: Some(*ideal), ..Default::default() }
        },
        Some(Number::ConstrainULongRange(range)) => Constraint {
            min: range.parent.min,
            max: range.parent.max,
            exact: range.exact,
            ideal: range.ideal,
        },
    }
}

fn double(wish: &Option<Double>) -> Constraint<f64> {
    match wish {
        None => Constraint::default(),
        Some(Double::Double(ideal)) => {
            Constraint { ideal: Some(**ideal), ..Default::default() }
        },
        Some(Double::ConstrainDoubleRange(range)) => Constraint {
            min: range.parent.min.map(|value| *value),
            max: range.parent.max.map(|value| *value),
            exact: range.exact.map(|value| *value),
            ideal: range.ideal.map(|value| *value),
        },
    }
}

fn boolean(wish: &Option<Boolean>) -> Constraint<bool> {
    match wish {
        None => Constraint::default(),
        Some(Boolean::Boolean(ideal)) => {
            Constraint { ideal: Some(*ideal), ..Default::default() }
        },
        Some(Boolean::ConstrainBooleanParameters(either)) => {
            Constraint { exact: either.exact, ideal: either.ideal, ..Default::default() }
        },
    }
}

/// What it must be, and what it should be.
fn text(wish: &Option<Text>) -> (Vec<String>, Vec<String>) {
    let list = |names: &Option<StringOrStringSequence>| match names {
        None => Vec::new(),
        Some(StringOrStringSequence::String(name)) => vec![name.to_string()],
        Some(StringOrStringSequence::StringSequence(names)) => {
            names.iter().map(|name| name.to_string()).collect()
        },
    };
    match wish {
        None => Default::default(),
        Some(Text::String(name)) => (Vec::new(), vec![name.to_string()]),
        Some(Text::StringSequence(names)) => {
            (Vec::new(), names.iter().map(|name| name.to_string()).collect())
        },
        Some(Text::ConstrainDOMStringParameters(names)) => {
            (list(&names.exact), list(&names.ideal))
        },
    }
}

fn one(wish: &Option<Text>) -> Constraint<String> {
    let (exact, ideal) = text(wish);
    Constraint {
        exact: exact.into_iter().next(),
        ideal: ideal.into_iter().next(),
        ..Default::default()
    }
}

fn device(id: &Option<Text>, group: &Option<Text>) -> DeviceWish {
    let (exact, ideal) = text(id);
    DeviceWish { exact, ideal, exact_group: text(group).0 }
}

/// Sanderling: pictures a second of what extensions capture.
const USUAL_RATE: f64 = 30.0;

/// The name that the browser gave what an extension may capture, as with `chrome.tabCapture`.
fn name(constraints: &MediaTrackConstraints) -> Option<String> {
    let set = &constraints.parent;
    let mandatory = set.mandatory.as_ref();
    let name = (mandatory.and_then(|mandatory| mandatory.chromeMediaSourceId.as_ref()))
        .or(set.chromeMediaSourceId.as_ref())?;
    Some(name.to_string())
}

/// The largest size of a picture that the page wants, and how many a second.
fn limits(constraints: &MediaTrackConstraints) -> ((Option<u32>, Option<u32>), f64) {
    let set = &constraints.parent;
    let mandatory = set.mandatory.as_ref();
    let most = |wish: Constraint<u32>| wish.exact.or(wish.max).or(wish.ideal);
    let width = mandatory.and_then(|mandatory| mandatory.maxWidth);
    let height = mandatory.and_then(|mandatory| mandatory.maxHeight);
    let rate = double(&set.frameRate);
    let rate = (mandatory.and_then(|mandatory| mandatory.maxFrameRate).map(|rate| *rate))
        .or(rate.exact)
        .or(rate.max)
        .or(rate.ideal);
    let width = width.or_else(|| most(number(&set.width)));
    let height = height.or_else(|| most(number(&set.height)));
    ((width, height), rate.unwrap_or(USUAL_RATE).min(USUAL_RATE))
}

/// For pages of extensions: a tab, a window or a screen that has a name. Nobody is asked, as the
/// browser gives a name only to those who may have it. None if there is no name.
pub(crate) fn capture_named(
    cx: &mut JSContext,
    global: &GlobalScope,
    audio: Option<&MediaTrackConstraints>,
    video: Option<&MediaTrackConstraints>,
) -> Option<Fallible<DomRoot<MediaStream>>> {
    let (audio, video) = (audio.and_then(name), video.and_then(|it| Some((name(it)?, limits(it)))));
    if audio.is_none() && video.is_none() {
        return None;
    }
    let page = global.pipeline_id();
    let refused = |what: &str| Error::Abort(Some(format!("Error starting {what} capture")));
    let mut tracks = Vec::new();
    let mut is_silent = false;
    if let Some((name, (most, rate))) = video {
        let Some((track, surface)) = sanderling_media::capture_picture(name, page, most, rate)
        else {
            return Some(Err(refused("screen")));
        };
        // Screens and windows have no sound. As in Chrome, their picture then comes alone.
        is_silent = surface != Surface::Tab;
        let (label, surface) = match surface {
            Surface::Tab => ("web-contents-media-stream://", "browser"),
            Surface::Window => ("window:0:0", "window"),
            Surface::Screen => ("screen:0:0", "monitor"),
        };
        tracks.push((track, CaptureSettings {
            label: label.into(),
            frame_rate: rate,
            surface: Some(surface.into()),
            ..Default::default()
        }));
    }
    if let Some(name) = audio.filter(|_| !is_silent) {
        let Some(track) = sanderling_media::capture_sound(name, page) else {
            return Some(Err(refused("tab")));
        };
        let settings = CaptureSettings { label: "Tab audio".into(), channels: 2, ..Default::default() };
        tracks.insert(0, (track, settings));
    }
    let stream = MediaStream::new(cx, global);
    for (track, settings) in tracks {
        stream.add_track(&MediaStreamTrack::new(cx, global, track, settings));
    }
    Some(Ok(stream))
}

pub(crate) fn video_wish(constraints: &MediaTrackConstraints) -> VideoWish {
    let set = &constraints.parent;
    VideoWish {
        device: device(&set.deviceId, &set.groupId),
        width: number(&set.width),
        height: number(&set.height),
        aspect_ratio: double(&set.aspectRatio),
        frame_rate: double(&set.frameRate),
        facing: one(&set.facingMode),
        surface: one(&set.displaySurface),
    }
}

pub(crate) fn audio_wish(constraints: &MediaTrackConstraints) -> AudioWish {
    let set = &constraints.parent;
    AudioWish {
        device: device(&set.deviceId, &set.groupId),
        echo_cancellation: boolean(&set.echoCancellation),
        noise_suppression: boolean(&set.noiseSuppression),
        auto_gain: boolean(&set.autoGainControl),
    }
}

/// The first constraint that something open does not fulfil.
pub(crate) fn unfulfilled(settings: &CaptureSettings, wishes: &Wishes) -> Option<&'static str> {
    fn misses<T: PartialOrd + Copy>(wish: &Constraint<T>, is: T) -> bool {
        // Pictures can be made smaller, so only what is too small is missing.
        wish.min.is_some_and(|min| is < min) || wish.exact.is_some_and(|exact| is < exact)
    }
    if let Some(video) = &wishes.video {
        let device = &video.device.exact;
        if misses(&video.width, settings.width) {
            return Some("width");
        } else if misses(&video.height, settings.height) {
            return Some("height");
        } else if misses(&video.frame_rate, settings.frame_rate) {
            return Some("frameRate");
        } else if !device.is_empty() && !device.contains(&settings.device) {
            return Some("deviceId");
        }
    }
    if let Some(audio) = &wishes.audio {
        let device = &audio.device.exact;
        if !device.is_empty() && !device.contains(&settings.device) {
            return Some("deviceId");
        }
    }
    None
}

/// Asks the browser process, and settles `promise` with a stream when the user has answered.
pub(crate) fn capture(
    window: &Window,
    wish: CaptureWish,
    wishes: Wishes,
    promise: &RootedPromise,
) {
    let global = window.as_global_scope();
    let task_source = global.task_manager().media_element_task_source().to_sendable();
    let mut trusted = Some((TrustedPromise::from(promise), Trusted::new(window), wishes));
    let callback = GenericCallback::new(
        move |answer: Result<Result<Vec<CapturedTrack>, CaptureError>, _>| {
            let Some((promise, window, wishes)) = trusted.take() else {
                return;
            };
            let answer = answer.unwrap_or(Err(CaptureError::NotAllowed));
            // If the page has gone in the meantime, this never runs, and the devices close.
            task_source.queue(task!(captured: move |cx| {
                let promise = promise.root(cx);
                let window = window.root();
                let global = window.as_global_scope();
                match answer {
                    Ok(tracks) => {
                        let stream = MediaStream::new(cx, global);
                        for track in tracks {
                            if let Some(track) = open(cx, global, track, &wishes) {
                                stream.add_track(&track);
                            }
                        }
                        promise.resolve_native(cx, &stream);
                    },
                    Err(CaptureError::Overconstrained(name)) => {
                        let error = OverconstrainedError::new(cx, global, &name, "");
                        promise.reject_native(cx, &error);
                    },
                    Err(CaptureError::NotAllowed) => promise.reject_error(
                        cx,
                        Error::NotAllowed(Some("Permission denied".to_owned())),
                    ),
                    Err(CaptureError::NotFound) => promise.reject_error(
                        cx,
                        Error::NotFound(Some("Requested device not found".to_owned())),
                    ),
                    Err(CaptureError::NotReadable) => promise.reject_error(
                        cx,
                        Error::NotReadable(Some("Could not start the device".to_owned())),
                    ),
                }
            }));
        },
    );
    window.send_to_embedder(EmbedderMsg::Capture(
        window.webview_id(),
        global.origin().immutable().clone(),
        Box::new(wish),
        callback.expect("Could not create a callback"),
    ));
}

/// Makes a track of a device, whose pictures or sound come on a thread of their own.
fn open(
    cx: &mut js::context::JSContext,
    global: &GlobalScope,
    captured: CapturedTrack,
    wishes: &Wishes,
) -> Option<crate::dom::bindings::root::DomRoot<MediaStreamTrack>> {
    let CapturedTrack { kind, settings, media, control } = captured;
    let is_sound = kind == CaptureKind::Microphone;
    let kind = if is_sound { MediaStreamType::Audio } else { MediaStreamType::Video };
    // The device closes when this end of the channel goes, whatever the thread is waiting for.
    let control = std::sync::Arc::new(std::sync::Mutex::new(Some(control)));
    let other = control.clone();
    let (track, feed) = StreamTrack::new(kind, move || {
        other.lock().unwrap_or_else(|error| error.into_inner()).take();
    });
    let color = Default::default();
    let thread = thread::Builder::new().name("Capture".into()).spawn(move || {
        while let Ok(captured) = media.recv() {
            match captured {
                Captured::Picture { time, width, height, pixels } => {
                    if let Some(picture) = Picture::new(time, width, height, pixels, color) {
                        feed.picture(Frame { picture, rotation: 0 });
                    }
                    let control = control.lock().unwrap_or_else(|error| error.into_inner());
                    let Some(control) = &*control else { return };
                    if control.send(CaptureControl::Took).is_err() {
                        return;
                    }
                },
                Captured::Sound { time, samples } => feed.sound(LiveSound { time, samples }),
            }
        }
    });
    thread.ok()?;
    let object = MediaStreamTrack::new(cx, global, track, settings);
    object.set_wishes(match is_sound {
        true => Wishes { audio: wishes.audio.clone(), video: None },
        false => Wishes { audio: None, video: wishes.video.clone() },
    });
    Some(object)
}
