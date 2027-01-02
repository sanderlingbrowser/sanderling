/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::JSObject;
use js::jsval::{NullValue, UndefinedValue};
use js::rust::HandleObject;
use crate::dom::bindings::codegen::Bindings::MessagePortBinding::MessagePortMethods;
use script_bindings::reflector::{DomObject, reflect_weak_referenceable_dom_object_with_proto};
use script_bindings::weakref::WeakRef;
use servo_media::audio::audio_node::{AudioNodeInit, AudioNodeType};
use servo_media::audio::graph::NodeId;
use servo_media::audio::param::{ParamRate, ParamType};
use servo_media::audio::worklet_node::{WorkletOptions, WorkletParameter};

use crate::dom::audio::audionode::{
    AudioNode, AudioNodeOptionsHelper, MAX_CHANNEL_COUNT, UnwrappedAudioNodeOptions,
};
use crate::dom::audio::audioparam::AudioParam;
use crate::dom::audio::audioparammap::AudioParamMap;
use crate::dom::audio::audioworklet::Parameter;
use crate::dom::audio::audioworkletglobalscope::{AudioWorkletGlobalScope, TellFailure};
use crate::dom::audio::baseaudiocontext::BaseAudioContext;
use crate::dom::bindings::codegen::Bindings::AudioNodeBinding::{
    ChannelCountMode, ChannelInterpretation,
};
use crate::dom::bindings::codegen::Bindings::AudioParamBinding::{
    AudioParamMethods, AutomationRate,
};
use crate::dom::bindings::codegen::Bindings::AudioWorkletNodeBinding::{
    AudioWorkletNodeMethods, AudioWorkletNodeOptions,
};
use crate::dom::bindings::codegen::Bindings::BaseAudioContextBinding::BaseAudioContextMethods;
use crate::dom::bindings::error::{Error, ErrorInfo, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::console::Console;
use crate::dom::errorevent::ErrorEvent;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::messageport::MessagePort;
use crate::dom::offlineaudiocontext::OfflineAudioContext;
use crate::dom::window::Window;
use crate::dom::worklet::WorkletScheduler;

thread_local! {
    /// The nodes of this thread by their numbers, for what their worklets say. They don't keep the
    /// nodes alive.
    static NODES: RefCell<HashMap<u64, WeakRef<AudioWorkletNode>>> = RefCell::default();
    static LAST_NUMBER: Cell<u64> = const { Cell::new(0) };
}

/// <https://webaudio.github.io/web-audio-api/#audioworkletnode>
#[dom_struct]
pub(crate) struct AudioWorkletNode {
    node: AudioNode,
    parameters: Dom<AudioParamMap>,
    port: Dom<MessagePort>,
}

/// Removes the processor when nothing makes sound with it any more.
struct Asker {
    number: u64,
    scheduler: WorkletScheduler,
}

impl Drop for Asker {
    fn drop(&mut self) {
        let number = self.number;
        self.scheduler.schedule(Box::new(move |_, global| {
            if let Some(global) = global.downcast::<AudioWorkletGlobalScope>() {
                global.forget_processor(number);
            }
        }));
    }
}

impl AudioWorkletNode {
    fn new_inherited(
        node_id: Option<NodeId>,
        context: &BaseAudioContext,
        node_options: UnwrappedAudioNodeOptions,
        options: &AudioWorkletNodeOptions,
        parameters: &AudioParamMap,
        port: &MessagePort,
    ) -> Self {
        Self {
            node: AudioNode::new_inherited(
                node_id,
                context,
                node_options,
                options.numberOfInputs,
                options.numberOfOutputs,
            ),
            parameters: Dom::from_ref(parameters),
            port: Dom::from_ref(port),
        }
    }

    /// Fires `processorerror`.
    fn has_failed(&self, cx: &mut JSContext, info: ErrorInfo) {
        let global = self.global();
        let text = format!(
            "Error in an audio worklet at {}:{}:{} {}",
            info.filename, info.lineno, info.column, info.message
        );
        Console::internal_error(cx, &global, text);
        rooted!(&in(cx) let error = NullValue());
        let event = ErrorEvent::new(
            cx,
            &global,
            atom!("processorerror"),
            EventBubbles::DoesNotBubble,
            EventCancelable::NotCancelable,
            info.message.as_str().into(),
            info.filename.as_str().into(),
            info.lineno,
            info.column,
            error.handle(),
        );
        event.upcast::<Event>().fire(cx, self.upcast::<EventTarget>());
    }
}

/// How many channels each output has, or `None` if it follows the input.
/// <https://webaudio.github.io/web-audio-api/#configuring-channels-with-audioworkletnodeoptions>
fn channels_of_outputs(options: &AudioWorkletNodeOptions) -> Fallible<Option<Vec<u8>>> {
    let (inputs, outputs) = (options.numberOfInputs, options.numberOfOutputs);
    if inputs == 0 && outputs == 0 {
        return Err(Error::NotSupported(Some(
            "The node has neither inputs nor outputs".into(),
        )));
    }
    // Others have no limit, but nobody needs as many as fit in the number.
    const MOST: u32 = 1024;
    if inputs > MOST || outputs > MOST {
        return Err(Error::NotSupported(Some("Too many inputs or outputs".into())));
    }
    let Some(counts) = &options.outputChannelCount else {
        let follows_input = inputs == 1 && outputs == 1;
        return Ok((!follows_input).then(|| vec![1; outputs as usize]));
    };
    if counts.iter().any(|count| *count == 0 || *count > MAX_CHANNEL_COUNT) {
        return Err(Error::NotSupported(Some(
            "The number of channels is not supported".into(),
        )));
    }
    if counts.len() != outputs as usize {
        return Err(Error::IndexSize(Some(
            "outputChannelCount needs a number for each output".into(),
        )));
    }
    Ok(Some(counts.iter().map(|count| *count as u8).collect()))
}

impl AudioWorkletNodeMethods<crate::DomTypeHolder> for AudioWorkletNode {
    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletnode-audioworkletnode>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        context: &BaseAudioContext,
        name: DOMString,
        options: &AudioWorkletNodeOptions,
    ) -> Fallible<DomRoot<AudioWorkletNode>> {
        let name = name.to_string();
        let worklet = context.AudioWorklet(cx);
        let parameters: Option<Vec<Parameter>> = worklet.shared().processors().get(&name).cloned();
        let (Some(parameters), Some(scheduler)) = (parameters, worklet.scheduler()) else {
            return Err(Error::InvalidState(Some(format!(
                "No module has registered the processor {name}"
            ))));
        };
        let outputs = channels_of_outputs(options)?;
        let node_options =
            options
                .parent
                .unwrap_or(2, ChannelCountMode::Max, ChannelInterpretation::Speakers);
        if AudioNode::channel_count_check(node_options.count) {
            return Err(Error::NotSupported(Some(
                "Channel count not supported".into(),
            )));
        }

        // One port stays here, and the other goes to the worklet with the options.
        let global = window.upcast::<GlobalScope>();
        let port = MessagePort::new(cx, global);
        let other_port = MessagePort::new(cx, global);
        global.track_message_port(&port, None);
        global.track_message_port(&other_port, None);
        global.entangle_ports(*port.message_port_id(), *other_port.message_port_id());
        rooted!(&in(cx) let mut options_value = UndefinedValue());
        options.to_jsval(cx, options_value.handle_mut());
        auto_root!(&in(cx) let transfer = vec![other_port.reflector().get_jsobject().get()]);
        let options_data = structuredclone::write_shared(
            cx,
            global,
            options_value.handle(),
            Some(transfer),
        )
        .inspect_err(|_| {
            // Nobody will ever have them.
            port.Close(cx);
            other_port.Close(cx);
        })?;

        let number = LAST_NUMBER.get() + 1;
        LAST_NUMBER.set(number);
        let task_source = global.task_manager().dom_manipulation_task_source().to_sendable();
        let tell_failure: TellFailure = Box::new(move |info| {
            task_source.queue(task!(processor_error: move |cx| {
                let node = NODES.with_borrow(|nodes| nodes.get(&number)?.root());
                if let Some(node) = node {
                    node.has_failed(cx, info);
                }
            }));
        });
        let sample_rate = f64::from(*context.SampleRate());
        let frame = (*context.CurrentTime() * sample_rate).round() as u64;
        let names = parameters.iter().map(|parameter| parameter.name.clone()).collect();
        // Before the node is there, which asks it for sound.
        scheduler.schedule(Box::new(move |cx, global| {
            if let Some(global) = global.downcast::<AudioWorkletGlobalScope>() {
                global.make_processor(
                    cx, number, &name, options_data, names, frame, tell_failure,
                );
            }
        }));

        // How long the thread for sound waits for the script. Nobody hears an offline context.
        let patience = if context.is::<OfflineAudioContext>() {
            Duration::from_secs(20)
        } else {
            Duration::from_secs(1)
        };
        let asker = Asker { number, scheduler };
        let init = AudioNodeInit::AudioWorkletNode(WorkletOptions {
            inputs: options.numberOfInputs,
            outputs,
            parameters: parameters
                .iter()
                .map(|parameter| WorkletParameter {
                    value: parameter.default,
                    rate: parameter.rate,
                })
                .collect(),
            patience,
            ask: Box::new(move |block, answer| {
                let number = asker.number;
                asker.scheduler.schedule(Box::new(move |cx, global| {
                    if let Some(global) = global.downcast::<AudioWorkletGlobalScope>() {
                        global.process(cx, number, block, answer);
                    }
                }));
            }),
        });
        let node_id = AudioNode::generate_audio_node_id(cx, &node_options, init, context);

        let mut entries = Vec::with_capacity(parameters.len());
        for (index, parameter) in parameters.into_iter().enumerate() {
            let rate = match parameter.rate {
                ParamRate::ARate => AutomationRate::A_rate,
                ParamRate::KRate => AutomationRate::K_rate,
            };
            let param = AudioParam::new(
                cx,
                window,
                context,
                node_id,
                AudioNodeType::AudioWorkletNode,
                ParamType::Worklet(index as u32),
                rate,
                parameter.default,
                parameter.min,
                parameter.max,
            );
            let wanted = options.parameterData.as_ref().and_then(|data| {
                let (_, value) = data.iter().find(|(name, _)| **name == *parameter.name)?;
                // A page can give any double, and one too large would become infinite.
                Some((**value).clamp(f32::MIN.into(), f32::MAX.into()) as f32)
            });
            if let Some(value) = wanted {
                param.SetValue(Finite::wrap(value));
            }
            entries.push((parameter.name, param));
        }
        let parameters = AudioParamMap::new(cx, window, entries);

        let node = Self::new_inherited(
            node_id,
            context,
            node_options,
            options,
            &parameters,
            &port,
        );
        let node = reflect_weak_referenceable_dom_object_with_proto(cx, Rc::new(node), window, proto);
        NODES.with_borrow_mut(|nodes| {
            nodes.retain(|_, node| node.root().is_some());
            nodes.insert(number, WeakRef::new(&*node));
        });
        Ok(node)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletnode-parameters>
    fn Parameters(&self) -> DomRoot<AudioParamMap> {
        DomRoot::from_ref(&self.parameters)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletnode-port>
    fn Port(&self) -> DomRoot<MessagePort> {
        DomRoot::from_ref(&self.port)
    }

    // <https://webaudio.github.io/web-audio-api/#dom-audioworkletnode-onprocessorerror>
    event_handler!(processorerror, GetOnprocessorerror, SetOnprocessorerror);
}
