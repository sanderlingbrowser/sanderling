/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://w3c.github.io/media-capabilities/>. What there is to know about
//! codecs is in `sanderling_media::capabilities`.

use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use std::thread;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use sanderling_media::capabilities::{self, AudioQuestion, Purpose, VideoQuestion};
use sanderling_media::{Playing, Stream};
use script_bindings::num::Finite;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::MediaCapabilitiesBinding::{
    AudioConfiguration, ColorGamut, HdrMetadataType, MediaCapabilitiesDecodingInfo,
    MediaCapabilitiesEncodingInfo, MediaCapabilitiesInfo, MediaCapabilitiesMethods,
    MediaConfiguration, MediaDecodingConfiguration, MediaDecodingType, MediaEncodingConfiguration,
    MediaEncodingType, TransferFunction, VideoConfiguration,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::TrustedPromise;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct MediaCapabilities {
    reflector_: Reflector,
}

impl MediaCapabilities {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<MediaCapabilities> {
        let capabilities = MediaCapabilities { reflector_: Reflector::new() };
        reflect_dom_object(cx, Box::new(capabilities), global)
    }

    /// Finds the answer on another thread, because it can take until a process with decoders has
    /// started, and settles the promise here with what `reply` does.
    fn answer(
        &self,
        promise: &RootedPromise,
        asked: Asked,
        purpose: Purpose,
        reply: impl FnOnce(&mut JSContext, &RootedPromise, MediaCapabilitiesInfo, Asked)
            + Send
            + 'static,
    ) {
        let task_source = self.global().task_manager().dom_manipulation_task_source().to_sendable();
        let promise = TrustedPromise::from(promise);
        in_turn(Box::new(move || {
            let Playing { supported, smooth, power_efficient } = asked.answer(purpose);
            task_source.queue(task!(media_capabilities: move |cx| {
                let promise = promise.root(cx);
                let info = MediaCapabilitiesInfo {
                    supported,
                    smooth,
                    powerEfficient: power_efficient,
                };
                reply(cx, &promise, info, asked);
            }));
        }));
    }
}

type Work = Box<dyn FnOnce() + Send>;

/// All questions of this process have one thread together. Players ask dozens at once.
fn in_turn(work: Work) {
    static WORKER: OnceLock<Option<Sender<Work>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = channel::<Work>();
        let builder = thread::Builder::new().name("MediaQuestions".into());
        let thread = builder.spawn(move || receiver.into_iter().for_each(|work| work()));
        thread.ok().map(|_| sender)
    });
    match worker {
        Some(worker) => _ = worker.send(work),
        // Better late than never.
        None => work(),
    }
}

/// What a page has asked. The answer has a copy of it.
struct Asked {
    video: Option<AskedVideo>,
    audio: Option<AskedAudio>,
}

struct AskedVideo {
    kind: String,
    stream: Stream,
    alpha: Option<bool>,
    metadata: Option<HdrMetadataType>,
    gamut: Option<ColorGamut>,
    transfer: Option<TransferFunction>,
    scalability: Option<String>,
    spatial: Option<bool>,
}

struct AskedAudio {
    kind: String,
    channels: Option<String>,
    bitrate: Option<u64>,
    rate: Option<u32>,
    spatial: Option<bool>,
}

impl Asked {
    /// <https://w3c.github.io/media-capabilities/#valid-mediaconfiguration>
    fn read(configuration: &MediaConfiguration, purpose: Purpose) -> Result<Self, Error> {
        let mistake = |what: &std::ffi::CStr| Err(Error::Type(what.to_owned()));
        if configuration.video.is_none() && configuration.audio.is_none() {
            return mistake(c"The configuration has neither audio nor video");
        }
        if let Some(audio) = &configuration.audio &&
            !capabilities::is_valid(&audio.contentType.str(), false, purpose)
        {
            return mistake(c"The audio configuration has no valid contentType");
        }
        if let Some(video) = &configuration.video {
            if !capabilities::is_valid(&video.contentType.str(), true, purpose) {
                return mistake(c"The video configuration has no valid contentType");
            }
            if *video.framerate <= 0.0 {
                return mistake(c"The framerate is not greater than zero");
            }
        }
        Ok(Self {
            video: configuration.video.as_ref().map(|video| AskedVideo {
                kind: video.contentType.to_string(),
                stream: Stream {
                    width: video.width,
                    height: video.height,
                    bitrate: video.bitrate,
                    rate: *video.framerate,
                },
                alpha: video.hasAlphaChannel,
                metadata: video.hdrMetadataType,
                gamut: video.colorGamut,
                transfer: video.transferFunction,
                scalability: video.scalabilityMode.as_ref().map(|mode| mode.to_string()),
                spatial: video.spatialScalability,
            }),
            audio: configuration.audio.as_ref().map(|audio| AskedAudio {
                kind: audio.contentType.to_string(),
                channels: audio.channels.as_ref().map(|channels| channels.to_string()),
                bitrate: audio.bitrate,
                rate: audio.samplerate,
                spatial: audio.spatialRendering,
            }),
        })
    }

    fn answer(&self, purpose: Purpose) -> Playing {
        let video = self.video.as_ref().map(|video| VideoQuestion {
            kind: video.kind.clone(),
            stream: video.stream,
            alpha: video.alpha == Some(true),
            hdr: video.metadata.is_some() ||
                video.gamut.is_some_and(|gamut| gamut != ColorGamut::Srgb) ||
                video.transfer.is_some_and(|transfer| transfer != TransferFunction::Srgb),
            layers: video.spatial == Some(true) ||
                video.scalability.as_ref().is_some_and(|mode| mode != "L1T1"),
        });
        let audio = self.audio.as_ref().map(|audio| AudioQuestion {
            kind: audio.kind.clone(),
            spatial: audio.spatial == Some(true),
        });
        capabilities::answer(purpose, video, audio)
    }

    fn into_configuration(self) -> MediaConfiguration {
        MediaConfiguration {
            video: self.video.map(|video| VideoConfiguration {
                contentType: video.kind.into(),
                width: video.stream.width,
                height: video.stream.height,
                bitrate: video.stream.bitrate,
                framerate: Finite::wrap(video.stream.rate),
                hasAlphaChannel: video.alpha,
                hdrMetadataType: video.metadata,
                colorGamut: video.gamut,
                transferFunction: video.transfer,
                scalabilityMode: video.scalability.map(Into::into),
                spatialScalability: video.spatial,
            }),
            audio: self.audio.map(|audio| AudioConfiguration {
                contentType: audio.kind.into(),
                channels: audio.channels.map(Into::into),
                bitrate: audio.bitrate,
                samplerate: audio.rate,
                spatialRendering: audio.spatial,
            }),
        }
    }
}

impl MediaCapabilitiesMethods<crate::DomTypeHolder> for MediaCapabilities {
    /// <https://w3c.github.io/media-capabilities/#dom-mediacapabilities-decodinginfo>
    fn DecodingInfo(
        &self,
        cx: &mut CurrentRealm,
        configuration: &MediaDecodingConfiguration,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let type_ = configuration.type_;
        let purpose = match type_ {
            MediaDecodingType::File => Purpose::File,
            MediaDecodingType::Media_source => Purpose::MediaSource,
            MediaDecodingType::Webrtc => Purpose::Receive,
        };
        let asked = match Asked::read(&configuration.parent, purpose) {
            Ok(asked) => asked,
            Err(error) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        // There are no key systems, and so no film that needs one can be played.
        let mut needs_keys = false;
        if let Some(keys) = &configuration.keySystemConfiguration {
            needs_keys = true;
            let global = self.global();
            let error = if purpose == Purpose::Receive ||
                keys.audio.is_some() && asked.audio.is_none() ||
                keys.video.is_some() && asked.video.is_none()
            {
                Some(Error::Type(c"The keySystemConfiguration does not fit the rest".into()))
            } else if !global.is::<Window>() {
                Some(Error::InvalidState(Some("Workers cannot use key systems".into())))
            } else if !global.is_secure_context() {
                Some(Error::Security(Some("Key systems need a secure context".into())))
            } else {
                None
            };
            if let Some(error) = error {
                promise.reject_error(cx, error);
                return promise;
            }
        }
        self.answer(&promise, asked, purpose, move |cx, promise, mut info, asked| {
            if needs_keys {
                info = MediaCapabilitiesInfo {
                    supported: false,
                    smooth: false,
                    powerEfficient: false,
                };
            }
            let info = MediaCapabilitiesDecodingInfo {
                parent: info,
                keySystemAccess: None,
                configuration: MediaDecodingConfiguration {
                    parent: asked.into_configuration(),
                    keySystemConfiguration: None,
                    type_,
                },
            };
            promise.resolve_native(cx, &info);
        });
        promise
    }

    /// <https://w3c.github.io/media-capabilities/#dom-mediacapabilities-encodinginfo>
    fn EncodingInfo(
        &self,
        cx: &mut CurrentRealm,
        configuration: &MediaEncodingConfiguration,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let type_ = configuration.type_;
        let purpose = match type_ {
            MediaEncodingType::Record => Purpose::Record,
            MediaEncodingType::Webrtc => Purpose::Send,
        };
        match Asked::read(&configuration.parent, purpose) {
            Ok(asked) => {
                self.answer(&promise, asked, purpose, move |cx, promise, info, asked| {
                    let info = MediaCapabilitiesEncodingInfo {
                        parent: info,
                        configuration: MediaEncodingConfiguration {
                            parent: asked.into_configuration(),
                            type_,
                        },
                    };
                    promise.resolve_native(cx, &info);
                });
            },
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }
}
