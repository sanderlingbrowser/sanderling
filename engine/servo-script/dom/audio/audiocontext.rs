/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::MediaElementAudioSourceNodeBinding::{
    MediaElementAudioSourceNodeMethods, MediaElementAudioSourceOptions,
};
use script_bindings::codegen::GenericBindings::MediaStreamAudioDestinationNodeBinding::MediaStreamAudioDestinationNodeMethods;
use script_bindings::codegen::GenericBindings::MediaStreamAudioSourceNodeBinding::{
    MediaStreamAudioSourceNodeMethods, MediaStreamAudioSourceOptions,
};
use script_bindings::codegen::GenericBindings::MediaStreamTrackAudioSourceNodeBinding::{
    MediaStreamTrackAudioSourceNodeMethods, MediaStreamTrackAudioSourceOptions,
};
use script_bindings::reflector::reflect_weak_referenceable_dom_object_with_proto;
use script_bindings::trace::RootedTraceableBox;
use servo_base::id::PipelineId;
use servo_media::audio::sink::Speaker;
use servo_media::audio::context::{LatencyCategory, ProcessingState, RealTimeAudioContextOptions};

use crate::conversions::Convert;
use crate::dom::audio::audiosinkinfo::AudioSinkInfo;
use crate::dom::audio::baseaudiocontext::{BaseAudioContext, BaseAudioContextOptions};
use crate::dom::audio::mediaelementaudiosourcenode::MediaElementAudioSourceNode;
use crate::dom::audio::mediastreamaudiodestinationnode::MediaStreamAudioDestinationNode;
use crate::dom::audio::mediastreamaudiosourcenode::MediaStreamAudioSourceNode;
use crate::dom::audio::mediastreamtrackaudiosourcenode::MediaStreamTrackAudioSourceNode;
use crate::dom::bindings::codegen::Bindings::AudioContextBinding::{
    AudioContextLatencyCategory, AudioContextMethods, AudioContextOptions, AudioSinkType,
    AudioTimestamp,
};
use crate::dom::bindings::codegen::Bindings::AudioNodeBinding::AudioNodeOptions;
use crate::dom::bindings::codegen::Bindings::BaseAudioContextBinding::AudioContextState;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::Bindings::BaseAudioContextBinding::BaseAudioContext_Binding::BaseAudioContextMethods;
use crate::dom::bindings::codegen::UnionTypes::{
    AudioContextLatencyCategoryOrDouble, StringOrAudioSinkInfo, StringOrAudioSinkOptions,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::mediadevices::find_speaker;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct AudioContext {
    context: BaseAudioContext,
    latency_hint: AudioContextLatencyCategory,
    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-baselatency>
    base_latency: f64,
    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-outputlatency>
    output_latency: f64,
    /// Added for Sanderling: what `sinkId` is when the sound goes to a speaker.
    speaker: RefCell<String>,
    /// What `sinkId` is when nobody hears it.
    silence: MutNullableDom<AudioSinkInfo>,
}

impl AudioContext {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    /// <https://webaudio.github.io/web-audio-api/#AudioContext-constructors>
    fn new_inherited(
        options: &AudioContextOptions,
        pipeline_id: PipelineId,
    ) -> Fallible<AudioContext> {
        // Steps 1-3.
        let context = BaseAudioContext::new_inherited(
            BaseAudioContextOptions::AudioContext(options.convert()),
            pipeline_id,
        )?;

        // Step 4.1.
        let latency_hint = match options.latencyHint {
            AudioContextLatencyCategoryOrDouble::AudioContextLatencyCategory(category) => category,
            AudioContextLatencyCategoryOrDouble::Double(_) => {
                AudioContextLatencyCategory::Interactive
            }, // TODO
        };

        // Step 4.2. The sample rate is set during the creation of the BaseAudioContext.
        // servo-media takes care of setting the default sample rate of the output device
        // and of resampling the audio output if needed.

        // Steps 5 and 6 of the construction algorithm will happen in `resume`,
        // after reflecting dom object.

        Ok(AudioContext {
            context,
            latency_hint,
            base_latency: 0.,   // TODO
            output_latency: 0., // TODO
            speaker: RefCell::default(),
            silence: Default::default(),
        })
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new(
        cx: &mut js::context::JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &AudioContextOptions,
    ) -> Fallible<DomRoot<AudioContext>> {
        let pipeline_id = window.pipeline_id();
        let context = AudioContext::new_inherited(options, pipeline_id)?;
        let context = reflect_weak_referenceable_dom_object_with_proto(
            cx,
            Rc::new(context),
            window,
            proto,
        );
        window.Document().track_audio_context(&context);
        context.set_first_speaker(cx, options);
        context.resume();
        Ok(context)
    }

    fn resume(&self) {
        // Step 5.
        if self.context.is_allowed_to_start() {
            // Step 6.
            self.context.resume();
        }
    }

    /// For the option of the constructor. There is nobody to tell if it fails, except with `error`.
    fn set_first_speaker(&self, cx: &mut JSContext, options: &AudioContextOptions) {
        match &options.sinkId {
            None => {},
            Some(StringOrAudioSinkOptions::AudioSinkOptions(options)) => {
                self.set_speaker(cx, String::new(), Some(options.type_));
            },
            Some(StringOrAudioSinkOptions::String(id)) => {
                let (id, context) = (id.to_string(), Trusted::new(self));
                let wanted = id.clone();
                find_speaker(self.global().as_window(), id, move |cx, found| {
                    let context = context.root();
                    match found {
                        Ok(()) => context.set_speaker(cx, wanted, None),
                        Err(_) => _ = context.upcast::<EventTarget>().fire_event(cx, atom!("error")),
                    }
                });
            },
        }
    }

    fn set_speaker(&self, cx: &mut JSContext, name: String, silent: Option<AudioSinkType>) {
        let speaker = match silent {
            Some(_) => Speaker::Nobody,
            None if name.is_empty() => Speaker::Default,
            None => Speaker::Named(name.clone()),
        };
        self.context.audio_context_impl().lock().unwrap().set_speaker(speaker);
        *self.speaker.borrow_mut() = name;
        let info = silent.map(|kind| AudioSinkInfo::new(cx, &self.global(), kind));
        self.silence.set(info.as_deref());
    }

    pub(crate) fn base(&self) -> DomRoot<BaseAudioContext> {
        DomRoot::from_ref(&self.context)
    }
}

impl AudioContextMethods<crate::DomTypeHolder> for AudioContext {
    /// <https://webaudio.github.io/web-audio-api/#AudioContext-constructors>
    fn Constructor(
        cx: &mut js::context::JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &AudioContextOptions,
    ) -> Fallible<DomRoot<AudioContext>> {
        AudioContext::new(cx, window, proto, options)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-baselatency>
    fn BaseLatency(&self) -> Finite<f64> {
        Finite::wrap(self.base_latency)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-outputlatency>
    fn OutputLatency(&self) -> Finite<f64> {
        Finite::wrap(self.output_latency)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-sinkid>
    fn SinkId(&self) -> StringOrAudioSinkInfo {
        match self.silence.get() {
            Some(info) => StringOrAudioSinkInfo::AudioSinkInfo(info),
            None => StringOrAudioSinkInfo::String(DOMString::from(&**self.speaker.borrow())),
        }
    }

    // https://webaudio.github.io/web-audio-api/#dom-audiocontext-onsinkchange
    event_handler!(sinkchange, GetOnsinkchange, SetOnsinkchange);

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-setsinkid>
    fn SetSinkId(&self, cx: &mut CurrentRealm, sink: StringOrAudioSinkOptions) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if self.context.control_thread_state() == ProcessingState::Closed {
            let why = "The AudioContext is closed";
            promise.reject_error(cx, Error::InvalidState(Some(why.into())));
            return promise;
        }
        let (id, silent) = match sink {
            StringOrAudioSinkOptions::String(id) => (id.to_string(), None),
            StringOrAudioSinkOptions::AudioSinkOptions(options) => {
                (String::new(), Some(options.type_))
            },
        };
        if silent.is_some() == self.silence.get().is_some() && *self.speaker.borrow() == id {
            promise.resolve_native(cx, &());
            return promise;
        }
        let (context, trusted) = (Trusted::new(self), TrustedPromise::from(&promise));
        let wanted = id.clone();
        find_speaker(self.global().as_window(), id, move |cx, found| {
            let (context, promise) = (context.root(), trusted.root(cx));
            if let Err(error) = found {
                return promise.reject_error(cx, error);
            }
            context.set_speaker(cx, wanted, silent);
            promise.resolve_native(cx, &());
            context.upcast::<EventTarget>().fire_event(cx, atom!("sinkchange"));
        });
        promise
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-outputlatency>
    fn GetOutputTimestamp(&self) -> AudioTimestamp {
        // TODO
        AudioTimestamp {
            contextTime: Some(Finite::wrap(0.)),
            performanceTime: Some(Finite::wrap(0.)),
        }
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-suspend>
    fn Suspend(&self, cx: &mut CurrentRealm) -> RootedPromise {
        // Step 1.
        let promise = Promise::new_in_realm(cx);

        // Step 2.
        if self.context.control_thread_state() == ProcessingState::Closed {
            promise.reject_error(
                cx,
                Error::InvalidState(Some("Cannot suspend a closed AudioContext".into())),
            );
            return promise;
        }

        self.context.stop_waiting_for_user();

        // Step 3.
        // Sanderling: it may also be on its way to running.
        if self.context.State() == AudioContextState::Suspended &&
            self.context.control_thread_state() != ProcessingState::Running
        {
            promise.resolve_native(cx, &());
            return promise;
        }

        // Steps 4 and 5.
        let trusted_promise = TrustedPromise::from(&promise);
        match self.context.audio_context_impl().lock().unwrap().suspend() {
            Some(_) => {
                let base_context = Trusted::new(&self.context);
                let context = Trusted::new(self);
                self.global().task_manager().dom_manipulation_task_source().queue(
                    task!(suspend_ok: move |cx| {
                        let base_context = base_context.root();
                        let context = context.root();
                        let promise = trusted_promise.root(cx);
                        promise.resolve_native(cx, &());
                        if base_context.State() != AudioContextState::Suspended {
                            base_context.set_state_attribute(AudioContextState::Suspended);
                            context.global().task_manager().dom_manipulation_task_source().queue_simple_event(
                                context.upcast(),
                                atom!("statechange"),
                            );
                        }
                    })
                );
            },
            None => {
                // The spec does not define the error case and `suspend` should
                // never fail, but we handle the case here for completion.
                self.global()
                    .task_manager()
                    .dom_manipulation_task_source()
                    .queue(task!(suspend_error: move |cx| {
                        let promise = trusted_promise.root(cx);
                        promise.reject_error(cx, Error::Type(c"Something went wrong".to_owned()));
                    }));
            },
        };

        // Step 6.
        promise
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-close>
    fn Close(&self, cx: &mut CurrentRealm) -> RootedPromise {
        // Step 1.
        let promise = Promise::new_in_realm(cx);

        // Step 2.
        if self.context.control_thread_state() == ProcessingState::Closed {
            promise.reject_error(
                cx,
                Error::InvalidState(Some("AudioContext is already closed".into())),
            );
            return promise;
        }

        self.context.stop_waiting_for_user();

        // Step 3.
        if self.context.State() == AudioContextState::Closed {
            promise.resolve_native(cx, &());
            return promise;
        }

        // Steps 4 and 5.
        let trusted_promise = TrustedPromise::from(&promise);
        match self.context.audio_context_impl().lock().unwrap().close() {
            Some(_) => {
                let base_context = Trusted::new(&self.context);
                let context = Trusted::new(self);
                self.global().task_manager().dom_manipulation_task_source().queue(
                    task!(suspend_ok: move |cx| {
                        let base_context = base_context.root();
                        let context = context.root();
                        let promise = trusted_promise.root(cx);
                        promise.resolve_native(cx, &());
                        if base_context.State() != AudioContextState::Closed {
                            base_context.set_state_attribute(AudioContextState::Closed);
                            context.global().task_manager().dom_manipulation_task_source().queue_simple_event(
                                context.upcast(),
                                atom!("statechange"),
                            );
                        }
                    })
                );
            },
            None => {
                // The spec does not define the error case and `suspend` should
                // never fail, but we handle the case here for completion.
                self.global()
                    .task_manager()
                    .dom_manipulation_task_source()
                    .queue(task!(suspend_error: move |cx| {
                        let promise = trusted_promise.root(cx);
                        promise.reject_error(cx, Error::Type(c"Something went wrong".to_owned()));
                    }));
            },
        };

        // Step 6.
        promise
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-createmediaelementsource>
    fn CreateMediaElementSource(
        &self,
        cx: &mut JSContext,
        media_element: &HTMLMediaElement,
    ) -> Fallible<DomRoot<MediaElementAudioSourceNode>> {
        let global = self.global();
        let window = global.as_window();
        let options = RootedTraceableBox::new(MediaElementAudioSourceOptions {
            mediaElement: Dom::from_ref(media_element),
        });
        MediaElementAudioSourceNode::Constructor(cx, window, None, self, &options)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-createmediastreamsource>
    fn CreateMediaStreamSource(
        &self,
        cx: &mut JSContext,
        stream: &MediaStream,
    ) -> Fallible<DomRoot<MediaStreamAudioSourceNode>> {
        let global = self.global();
        let window = global.as_window();
        let options = RootedTraceableBox::new(MediaStreamAudioSourceOptions {
            mediaStream: Dom::from_ref(stream),
        });
        MediaStreamAudioSourceNode::Constructor(cx, window, None, self, &options)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-createmediastreamtracksource>
    fn CreateMediaStreamTrackSource(
        &self,
        cx: &mut JSContext,
        track: &MediaStreamTrack,
    ) -> Fallible<DomRoot<MediaStreamTrackAudioSourceNode>> {
        let global = self.global();
        let window = global.as_window();
        let options = RootedTraceableBox::new(MediaStreamTrackAudioSourceOptions {
            mediaStreamTrack: Dom::from_ref(track),
        });
        MediaStreamTrackAudioSourceNode::Constructor(cx, window, None, self, &options)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audiocontext-createmediastreamdestination>
    fn CreateMediaStreamDestination(
        &self,
        cx: &mut JSContext,
    ) -> Fallible<DomRoot<MediaStreamAudioDestinationNode>> {
        let global = self.global();
        let window = global.as_window();
        MediaStreamAudioDestinationNode::Constructor(
            cx,
            window,
            None,
            self,
            &AudioNodeOptions::empty(),
        )
    }
}

impl Convert<LatencyCategory> for AudioContextLatencyCategory {
    fn convert(self) -> LatencyCategory {
        match self {
            AudioContextLatencyCategory::Balanced => LatencyCategory::Balanced,
            AudioContextLatencyCategory::Interactive => LatencyCategory::Interactive,
            AudioContextLatencyCategory::Playback => LatencyCategory::Playback,
        }
    }
}

impl Convert<RealTimeAudioContextOptions> for &AudioContextOptions {
    fn convert(self) -> RealTimeAudioContextOptions {
        RealTimeAudioContextOptions {
            sample_rate: *self.sampleRate.unwrap_or(Finite::wrap(44100.)),
            latency_hint: match self.latencyHint {
                AudioContextLatencyCategoryOrDouble::AudioContextLatencyCategory(category) => {
                    category.convert()
                },
                AudioContextLatencyCategoryOrDouble::Double(_) => LatencyCategory::Interactive, // TODO
            },
        }
    }
}
