/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex};

use dom_struct::dom_struct;
use euclid::default::Size2D;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleObject;
use pixels::{EncodedImageType, Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use sanderling_media::{Frame, Live, StreamTrack};
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};
use servo_constellation_traits::BlobImpl;
use servo_media::streams::MediaStreamType;

use crate::dom::bindings::codegen::Bindings::ImageCaptureBinding::{
    ImageCaptureMethods, MediaSettingsRange, PhotoCapabilities, PhotoSettings,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::TrustedPromise;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::blob::Blob;
use crate::dom::imagebitmap::ImageBitmap;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

/// Photos are the newest picture of the track: no device takes better ones for us.
///
/// <https://w3c.github.io/mediacapture-image/#imagecaptureapi>
#[dom_struct]
pub(crate) struct ImageCapture {
    reflector_: Reflector,
    track: Dom<MediaStreamTrack>,
}

fn snapshot(frame: &Frame) -> Snapshot {
    let (width, height) = frame.size();
    Snapshot::from_vec(
        Size2D::new(width, height),
        SnapshotPixelFormat::BGRA,
        SnapshotAlphaMode::Opaque,
        frame.to_bgra(),
    )
}

impl ImageCapture {
    /// Rejects the promise if there is no picture any more.
    fn is_live(&self, cx: &mut CurrentRealm, promise: &RootedPromise) -> bool {
        let is_live = !self.track.has_ended();
        if !is_live {
            let reason = "The track has ended".to_owned();
            promise.reject_error(cx, Error::InvalidState(Some(reason)));
        }
        is_live
    }

    /// Calls `take` in a task with the picture that is there, or with the first that comes. None if
    /// the track ends before.
    fn with_picture(
        &self,
        promise: &RootedPromise,
        take: impl FnOnce(&mut JSContext, RootedPromise, Option<Arc<Frame>>) + Send + 'static,
    ) {
        let task_source = self.global().task_manager().media_element_task_source().to_sendable();
        let mut waiting = Some((TrustedPromise::new(promise), take));
        let track: StreamTrack = self.track.stream_track().clone();
        // Whoever hears a track cannot let go of it within the call, so the task does.
        let listener = Arc::new(Mutex::new(None));
        let own = listener.clone();
        let hears = track.listen(move |live| {
            let picture = match live {
                Live::Picture(picture) => Some(picture),
                Live::Ended => None,
                Live::Sound(_) => return,
            };
            let Some((promise, take)) = waiting.take() else {
                return;
            };
            let own = own.clone();
            task_source.queue(task!(image_capture: move |cx| {
                own.lock().unwrap_or_else(|error| error.into_inner()).take();
                take(cx, promise.root(cx), picture);
            }));
        });
        // The task runs on this thread, so not before this.
        *listener.lock().unwrap_or_else(|error| error.into_inner()) = Some((hears, track));
    }
}

fn gone() -> Error {
    Error::Operation(Some("The track ended before there was a picture".to_owned()))
}

impl ImageCaptureMethods<crate::DomTypeHolder> for ImageCapture {
    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-imagecapture>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        track: &MediaStreamTrack,
    ) -> Fallible<DomRoot<ImageCapture>> {
        if track.ty() != MediaStreamType::Video {
            return Err(Error::NotSupported(Some("Only video tracks have pictures".to_owned())));
        }
        let capture = ImageCapture { reflector_: Reflector::new(), track: Dom::from_ref(track) };
        Ok(reflect_dom_object_with_proto(cx, Box::new(capture), window, proto))
    }

    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-track>
    fn Track(&self) -> DomRoot<MediaStreamTrack> {
        DomRoot::from_ref(&self.track)
    }

    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-takephoto>
    fn TakePhoto(&self, cx: &mut CurrentRealm, _: &PhotoSettings) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if !self.is_live(cx, &promise) {
            return promise;
        }
        self.with_picture(&promise, |cx, promise, picture| {
            let mut data = Vec::new();
            let encoded = picture.is_some_and(|picture| {
                snapshot(&picture)
                    .encode_for_mime_type(&EncodedImageType::Jpeg, Some(0.92), &mut data)
                    .is_ok()
            });
            if !encoded {
                return promise.reject_error(cx, gone());
            }
            let blob = BlobImpl::new_from_bytes(data, "image/jpeg".to_owned());
            let blob = Blob::new(cx, &promise.global(), blob);
            promise.resolve_native(cx, &blob);
        });
        promise
    }

    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-grabframe>
    fn GrabFrame(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if !self.is_live(cx, &promise) {
            return promise;
        }
        self.with_picture(&promise, |cx, promise, picture| match picture {
            Some(picture) => {
                let bitmap = ImageBitmap::new(cx, &promise.global(), snapshot(&picture));
                promise.resolve_native(cx, &bitmap);
            },
            None => promise.reject_error(cx, gone()),
        });
        promise
    }

    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-getphotocapabilities>
    fn GetPhotoCapabilities(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if !self.is_live(cx, &promise) {
            return promise;
        }
        let only = |length: u32| {
            let mut range = MediaSettingsRange::empty();
            range.min = Some(Finite::wrap(length.into()));
            range.max = Some(Finite::wrap(length.into()));
            range.step = Some(Finite::wrap(0.0));
            range
        };
        let mut found = PhotoCapabilities::empty();
        if let Some((width, height)) = self.track.stream_track().size() {
            found.imageWidth = Some(only(width));
            found.imageHeight = Some(only(height));
        }
        found.fillLightMode = Some(Vec::new());
        promise.resolve_native(cx, &found);
        promise
    }

    /// <https://w3c.github.io/mediacapture-image/#dom-imagecapture-getphotosettings>
    fn GetPhotoSettings(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if !self.is_live(cx, &promise) {
            return promise;
        }
        let mut found = PhotoSettings::empty();
        if let Some((width, height)) = self.track.stream_track().size() {
            found.imageWidth = Some(Finite::wrap(width.into()));
            found.imageHeight = Some(Finite::wrap(height.into()));
        }
        promise.resolve_native(cx, &found);
        promise
    }
}
