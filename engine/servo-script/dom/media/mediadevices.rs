/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::realm::CurrentRealm;
use embedder_traits::EmbedderMsg;
use embedder_traits::capture::{CaptureDevice, CaptureKind, CaptureWish};
use embedder_traits::frame_features::FrameFeature;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_base::generic_channel::GenericCallback;
use stylo_atoms::Atom;

use super::capturing::{self, audio_wish, video_wish};
use crate::dom::bindings::codegen::Bindings::MediaDeviceInfoBinding::MediaDeviceKind;
use crate::dom::bindings::codegen::Bindings::MediaDevicesBinding::{
    DisplayMediaStreamOptions, MediaDevicesMethods, MediaStreamConstraints,
    MediaTrackConstraints, MediaTrackSupportedConstraints,
};
use crate::dom::bindings::codegen::Bindings::PermissionStatusBinding::PermissionName;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::UnionTypes::BooleanOrMediaTrackConstraints;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::mediadeviceinfo::MediaDeviceInfo;
use crate::dom::mediastreamtrack::Wishes;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

/// Added for Sanderling: asks whether the page may play sound on the speaker with this id, and calls
/// `done` in a task. The id is empty for the default one. The browser only tells about those that
/// the page may know, and only these can be used.
///
/// <https://w3c.github.io/mediacapture-output/#dom-htmlmediaelement-setsinkid>
pub(crate) fn find_speaker(
    window: &Window,
    id: String,
    done: impl FnOnce(&mut JSContext, Result<(), Error>) + Send + 'static,
) {
    let global = window.as_global_scope();
    let task_source = global.task_manager().media_element_task_source().to_sendable();
    if id.is_empty() {
        task_source.queue(task!(default_speaker: move |cx| { done(cx, Ok(())); }));
        return;
    }
    let mut done = Some(done);
    let callback = GenericCallback::new(move |devices: Result<Vec<CaptureDevice>, _>| {
        let Some(done) = done.take() else {
            return;
        };
        let is_there = devices.unwrap_or_default().iter().any(|device| {
            matches!(device.kind, CaptureKind::Speaker) && device.id == id
        });
        task_source.queue(task!(speaker_found: move |cx| {
            let why = "There is no such speaker, or the page does not know of it";
            done(cx, if is_there { Ok(()) } else { Err(Error::NotFound(Some(why.into()))) });
        }));
    });
    window.send_to_embedder(EmbedderMsg::CaptureDevices(
        window.webview_id(),
        global.origin().immutable().clone(),
        callback.expect("Could not create a callback"),
    ));
}

#[dom_struct]
pub(crate) struct MediaDevices {
    eventtarget: EventTarget,
    /// Whether the browser process tells about devices that come and go.
    watches: Cell<bool>,
}

impl MediaDevices {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<MediaDevices> {
        let devices = MediaDevices {
            eventtarget: EventTarget::new_inherited(),
            watches: Cell::new(false),
        };
        reflect_dom_object(cx, Box::new(devices), global)
    }

    /// For `devicechange`. Pages that want to know always ask for the list first.
    fn watch(&self, window: &Window) {
        if self.watches.replace(true) {
            return;
        }
        let global = window.as_global_scope();
        let task_source = global.task_manager().media_element_task_source().to_sendable();
        let window_of_devices = Trusted::new(window);
        let callback = GenericCallback::new(move |_| {
            let window = window_of_devices.clone();
            task_source.queue(task!(devices_changed: move |cx| {
                let devices = window.root().Navigator(cx).devices(cx);
                devices.upcast::<EventTarget>().fire_event(cx, Atom::from("devicechange"));
            }));
        });
        if let Ok(callback) = callback {
            window.send_to_embedder(EmbedderMsg::WatchCaptureDevices(
                window.webview_id(),
                global.origin().immutable().clone(),
                callback,
            ));
        }
    }
}

fn given(wish: &BooleanOrMediaTrackConstraints) -> Option<&MediaTrackConstraints> {
    match wish {
        BooleanOrMediaTrackConstraints::Boolean(_) => None,
        BooleanOrMediaTrackConstraints::MediaTrackConstraints(constraints) => Some(constraints),
    }
}

/// Whether anything is wanted, and how.
fn wanted<T: Default>(
    wish: &BooleanOrMediaTrackConstraints,
    read: impl Fn(&MediaTrackConstraints) -> T,
) -> Option<T> {
    match wish {
        BooleanOrMediaTrackConstraints::Boolean(false) => None,
        BooleanOrMediaTrackConstraints::Boolean(true) => Some(T::default()),
        BooleanOrMediaTrackConstraints::MediaTrackConstraints(constraints) => {
            Some(read(constraints))
        },
    }
}

fn not_allowed(why: &str) -> Error {
    Error::NotAllowed(Some(why.to_owned()))
}

impl MediaDevicesMethods<crate::DomTypeHolder> for MediaDevices {
    event_handler!(devicechange, GetOndevicechange, SetOndevicechange);

    /// <https://w3c.github.io/mediacapture-main/#dom-mediadevices-getsupportedconstraints>
    fn GetSupportedConstraints(&self) -> MediaTrackSupportedConstraints {
        MediaTrackSupportedConstraints::empty()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediadevices-getusermedia>
    fn GetUserMedia(
        &self,
        cx: &mut CurrentRealm,
        constraints: &MediaStreamConstraints,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let global = self.global();
        let window = global.as_window();
        let named = capturing::capture_named(
            cx,
            &global,
            given(&constraints.audio),
            given(&constraints.video),
        );
        match named {
            Some(Ok(stream)) => {
                promise.resolve_native(cx, &stream);
                return promise;
            },
            Some(Err(error)) => {
                promise.reject_error(cx, error);
                return promise;
            },
            None => {},
        }
        let audio = wanted(&constraints.audio, audio_wish);
        let video = wanted(&constraints.video, video_wish);
        if audio.is_none() && video.is_none() {
            let why = c"At least one of audio and video must be requested".to_owned();
            promise.reject_error(cx, Error::Type(why));
            return promise;
        }
        let document = window.Document();
        if (audio.is_some() && !document.allowed_to_use_feature(PermissionName::Microphone))
            || (video.is_some() && !document.allowed_to_use_feature(PermissionName::Camera))
        {
            promise.reject_error(cx, not_allowed("The page around this frame does not allow it"));
            return promise;
        }
        let wishes = Wishes { audio: audio.clone(), video: video.clone() };
        capturing::capture(window, CaptureWish::Devices { audio, video }, wishes, &promise);
        promise
    }

    /// <https://w3c.github.io/mediacapture-screen-share/#dom-mediadevices-getdisplaymedia>
    ///
    /// There is never sound with it, which the standard allows.
    fn GetDisplayMedia(
        &self,
        cx: &mut CurrentRealm,
        options: &DisplayMediaStreamOptions,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let global = self.global();
        let window = global.as_window();
        let Some(video) = wanted(&options.video, video_wish) else {
            promise.reject_error(cx, Error::Type(c"video must be requested".to_owned()));
            return promise;
        };
        // What a user picks is not for the page to choose.
        let has_demands = video.width.min.is_some() ||
            video.width.exact.is_some() ||
            video.height.min.is_some() ||
            video.height.exact.is_some() ||
            video.frame_rate.min.is_some() ||
            video.frame_rate.exact.is_some();
        if has_demands {
            let why = c"min and exact constraints are not supported".to_owned();
            promise.reject_error(cx, Error::Type(why));
            return promise;
        }
        if !window.Document().is_fully_active() {
            promise.reject_error(cx, Error::InvalidState(None));
            return promise;
        }
        if !window.Document().allows(FrameFeature::DisplayCapture) {
            promise.reject_error(cx, not_allowed("The page around this frame does not allow it"));
            return promise;
        }
        if !window.has_transient_activation() {
            let why = "getDisplayMedia() needs a click or a key";
            promise.reject_error(cx, Error::InvalidState(Some(why.to_owned())));
            return promise;
        }
        window.consume_user_activation();
        let wishes = Wishes { audio: None, video: Some(video.clone()) };
        capturing::capture(window, CaptureWish::Screen(video), wishes, &promise);
        promise
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediadevices-enumeratedevices>
    fn EnumerateDevices(&self, cx: &mut JSContext) -> RootedPromise {
        let mut realm = CurrentRealm::assert(cx);
        let promise = Promise::new_in_realm(&mut realm);
        let global = self.global();
        let window = global.as_window();
        self.watch(window);
        let task_source = global.task_manager().media_element_task_source().to_sendable();
        let mut trusted = Some((TrustedPromise::from(&promise), Trusted::new(window)));
        let callback = GenericCallback::new(move |devices: Result<Vec<CaptureDevice>, _>| {
            let Some((promise, window)) = trusted.take() else {
                return;
            };
            task_source.queue(task!(devices_found: move |cx| {
                let promise = promise.root(cx);
                let window = window.root();
                let has = |feature| window.Document().allows(feature);
                let mut found = Vec::new();
                for device in devices.unwrap_or_default() {
                    let kind = match device.kind {
                        CaptureKind::Camera if !has(FrameFeature::Camera) => continue,
                        CaptureKind::Microphone if !has(FrameFeature::Microphone) => continue,
                        CaptureKind::Camera => MediaDeviceKind::Videoinput,
                        CaptureKind::Microphone => MediaDeviceKind::Audioinput,
                        CaptureKind::Speaker => MediaDeviceKind::Audiooutput,
                        CaptureKind::Screen => continue,
                    };
                    found.push(MediaDeviceInfo::new(
                        cx,
                        window.as_global_scope(),
                        &device.id,
                        kind,
                        &device.label,
                        &device.group,
                    ));
                }
                promise.resolve_native(cx, &found);
            }));
        });
        window.send_to_embedder(EmbedderMsg::CaptureDevices(
            window.webview_id(),
            global.origin().immutable().clone(),
            callback.expect("Could not create a callback"),
        ));
        promise
    }
}
