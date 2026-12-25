/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the wave shaper, which Servo's sound code has but does not offer to pages.

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::CustomAutoRooterGuard;
use js::rust::HandleObject;
use js::typedarray::{Float32, Float32Array, HeapFloat32Array};
use script_bindings::codegen::GenericBindings::WaveShaperNodeBinding::{
    OverSampleType, WaveShaperNodeMethods, WaveShaperOptions,
};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::trace::RootedTraceableBox;
use servo_media::audio::audio_node::{AudioNodeInit, AudioNodeMessage};
use servo_media::audio::graph::NodeId;
use servo_media::audio::wave_shaper_node::{
    OverSampleType as MediaOverSampleType, WaveShaperNodeMessage, WaveShaperNodeOptions,
};

use crate::conversions::Convert;
use crate::dom::audio::audionode::AudioNodeOptionsHelper;
use crate::dom::audio::baseaudiocontext::BaseAudioContext;
use crate::dom::audionode::UnwrappedAudioNodeOptions;
use crate::dom::bindings::buffer_source::HeapBufferSource;
use crate::dom::bindings::codegen::Bindings::AudioNodeBinding::{
    ChannelCountMode, ChannelInterpretation,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::root::DomRoot;
use crate::dom::types::AudioNode;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct WaveShaperNode {
    source_node: AudioNode,
    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-curve>
    #[ignore_malloc_size_of = "mozjs"]
    curve: HeapBufferSource<Float32>,
    has_curve: Cell<bool>,
    /// Whether a curve was ever set: `[[curve set]]`
    curve_set: Cell<bool>,
    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-oversample>
    oversample: Cell<OverSampleType>,
}

impl WaveShaperNode {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_inherited(
        node_id: Option<NodeId>,
        context: &BaseAudioContext,
        node_options: UnwrappedAudioNodeOptions,
        oversample: OverSampleType,
    ) -> Self {
        WaveShaperNode {
            source_node: AudioNode::new_inherited(node_id, context, node_options, 1, 1),
            curve: HeapBufferSource::default(),
            has_curve: Cell::new(false),
            curve_set: Cell::new(false),
            oversample: Cell::new(oversample),
        }
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-curve>
    fn set_curve(&self, cx: &mut JSContext, curve: Option<Vec<f32>>) -> ErrorResult {
        if let Some(curve) = &curve {
            if self.curve_set.get() || curve.len() < 2 {
                return Err(Error::InvalidState(Some(
                    "The curve is set already, or has fewer than two values".into(),
                )));
            }
            self.curve
                .set_data(cx, curve)
                .map_err(|()| Error::JSFailed)?;
            self.curve_set.set(true);
        }
        self.has_curve.set(curve.is_some());
        self.source_node.message(AudioNodeMessage::WaveShaperNode(
            WaveShaperNodeMessage::SetCurve(curve),
        ));
        Ok(())
    }
}

impl WaveShaperNodeMethods<crate::DomTypeHolder> for WaveShaperNode {
    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-waveshapernode>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        context: &BaseAudioContext,
        options: &WaveShaperOptions,
    ) -> Fallible<DomRoot<WaveShaperNode>> {
        let node_options =
            options
                .parent
                .unwrap_or(2, ChannelCountMode::Max, ChannelInterpretation::Speakers);
        if AudioNode::channel_count_check(node_options.count) {
            return Err(Error::NotSupported(Some(String::from(
                "Channel count not supported",
            ))));
        }

        let init = AudioNodeInit::WaveShaperNode(WaveShaperNodeOptions {
            curve: None,
            oversample: options.oversample.convert(),
        });
        let node_id = AudioNode::generate_audio_node_id(cx, &node_options, init, context);
        let node = reflect_dom_object_with_proto(
            cx,
            Box::new(WaveShaperNode::new_inherited(
                node_id,
                context,
                node_options,
                options.oversample,
            )),
            window,
            proto,
        );
        if let Some(curve) = &options.curve {
            node.set_curve(cx, Some(curve.iter().map(|value| **value).collect()))?;
        }
        Ok(node)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-curve>
    fn GetCurve(&self) -> Option<RootedTraceableBox<HeapFloat32Array>> {
        self.has_curve
            .get()
            .then(|| self.curve.typed_array_to_option())
            .flatten()
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-curve>
    fn SetCurve(
        &self,
        cx: &mut JSContext,
        curve: CustomAutoRooterGuard<Option<Float32Array>>,
    ) -> ErrorResult {
        let curve = curve.as_ref().and_then(|curve| curve.to_vec());
        self.set_curve(cx, curve)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-oversample>
    fn Oversample(&self) -> OverSampleType {
        self.oversample.get()
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-waveshapernode-oversample>
    fn SetOversample(&self, value: OverSampleType) {
        self.oversample.set(value);
        self.source_node.message(AudioNodeMessage::WaveShaperNode(
            WaveShaperNodeMessage::SetOversample(value.convert()),
        ));
    }
}

impl Convert<MediaOverSampleType> for OverSampleType {
    fn convert(self) -> MediaOverSampleType {
        match self {
            OverSampleType::None => MediaOverSampleType::None,
            OverSampleType::_2x => MediaOverSampleType::Double,
            OverSampleType::_4x => MediaOverSampleType::Quadruple,
        }
    }
}
