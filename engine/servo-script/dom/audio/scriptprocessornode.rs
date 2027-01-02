/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_media::audio::audio_node::AudioNodeInit;
use servo_media::audio::graph::NodeId;
use servo_media::audio::script_processor_node::{Channels, ScriptLink, ScriptProcessorOptions};

use crate::dom::audio::audiobuffer::AudioBuffer;
use crate::dom::audio::audionode::{AudioNode, MAX_CHANNEL_COUNT};
use crate::dom::audio::audioprocessingevent::AudioProcessingEvent;
use crate::dom::audio::baseaudiocontext::BaseAudioContext;
use crate::dom::audionode::UnwrappedAudioNodeOptions;
use crate::dom::bindings::codegen::Bindings::AudioNodeBinding::{
    ChannelCountMode, ChannelInterpretation,
};
use crate::dom::bindings::codegen::Bindings::BaseAudioContextBinding::BaseAudioContextMethods;
use crate::dom::bindings::codegen::Bindings::ScriptProcessorNodeBinding::ScriptProcessorNodeMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::window::Window;

/// Sanderling: this is out of date, but still in use for recording and for finding songs.
#[dom_struct]
pub(crate) struct ScriptProcessorNode {
    node: AudioNode,
    buffer_size: u32,
    outputs: u32,
    #[ignore_malloc_size_of = "Shared with the thread for sound"]
    #[no_trace]
    link: Arc<ScriptLink>,
}

impl ScriptProcessorNode {
    fn new_inherited(
        node_id: Option<NodeId>,
        context: &BaseAudioContext,
        node_options: UnwrappedAudioNodeOptions,
        buffer_size: u32,
        outputs: u32,
        link: Arc<ScriptLink>,
    ) -> Self {
        Self {
            node: AudioNode::new_inherited(node_id, context, node_options, 1, 1),
            buffer_size,
            outputs,
            link,
        }
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-baseaudiocontext-createscriptprocessor>
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        context: &BaseAudioContext,
        buffer_size: u32,
        inputs: u32,
        outputs: u32,
    ) -> Fallible<DomRoot<Self>> {
        let buffer_size = match buffer_size {
            // Whatever is good for the system.
            0 => 2048,
            256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384 => buffer_size,
            _ => {
                return Err(Error::IndexSize(Some(
                    "bufferSize must be 0 or a power of two between 256 and 16384".into(),
                )));
            },
        };
        if inputs == 0 && outputs == 0 || inputs > MAX_CHANNEL_COUNT || outputs > MAX_CHANNEL_COUNT {
            return Err(Error::IndexSize(Some(
                "The number of channels is not supported".into(),
            )));
        }
        let node_options = UnwrappedAudioNodeOptions {
            count: inputs.max(1),
            mode: ChannelCountMode::Explicit,
            interpretation: ChannelInterpretation::Speakers,
        };
        let link = Arc::<ScriptLink>::default();
        let init = AudioNodeInit::ScriptProcessorNode(ScriptProcessorOptions {
            size: buffer_size as usize,
            inputs: inputs as u8,
            outputs: outputs as u8,
            link: link.clone(),
        });
        let node_id = AudioNode::generate_audio_node_id(cx, &node_options, init, context);
        let node = Self::new_inherited(
            node_id,
            context,
            node_options,
            buffer_size,
            outputs,
            link.clone(),
        );
        let node = reflect_dom_object(cx, Box::new(node), window);
        let task_source = window
            .as_global_scope()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let this = Trusted::new(&*node);
        link.set_page(Box::new(move |channels, time| {
            let this = this.clone();
            task_source.queue(task!(audio_process: move |cx| {
                this.root().ask_script(cx, channels, time);
            }));
        }));
        Ok(node)
    }

    fn ask_script(&self, cx: &mut JSContext, input: Channels, time: f64) {
        let global = self.global();
        let window = global.as_window();
        let rate = *self.upcast::<AudioNode>().context().SampleRate();
        let size = self.buffer_size;
        let input = AudioBuffer::new_with_channel_data(cx, window, size, rate, input);
        let output = vec![vec![0.; size as usize]; self.outputs as usize];
        let output = AudioBuffer::new_with_channel_data(cx, window, size, rate, output);
        let event = AudioProcessingEvent::new(
            cx,
            window,
            atom!("audioprocess"),
            EventBubbles::DoesNotBubble,
            EventCancelable::NotCancelable,
            time,
            &input,
            &output,
        );
        event
            .upcast::<Event>()
            .fire(cx, self.upcast::<EventTarget>());
        let channels = output.get_channels(cx);
        self.link
            .answer(channels.map_or_else(Vec::new, |channels| channels.buffers.clone()));
    }
}

impl ScriptProcessorNodeMethods<crate::DomTypeHolder> for ScriptProcessorNode {
    // https://webaudio.github.io/web-audio-api/#dom-scriptprocessornode-onaudioprocess
    event_handler!(audioprocess, GetOnaudioprocess, SetOnaudioprocess);

    /// <https://webaudio.github.io/web-audio-api/#dom-scriptprocessornode-buffersize>
    fn BufferSize(&self) -> i32 {
        self.buffer_size as i32
    }
}
