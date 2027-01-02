/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::AudioContextBinding::{
    AudioSinkInfoMethods, AudioSinkType,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;

/// Added for Sanderling: says that an `AudioContext` is not heard.
///
/// <https://webaudio.github.io/web-audio-api/#AudioSinkInfo>
#[dom_struct]
pub(crate) struct AudioSinkInfo {
    reflector_: Reflector,
    kind: AudioSinkType,
}

impl AudioSinkInfo {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        kind: AudioSinkType,
    ) -> DomRoot<AudioSinkInfo> {
        let info = AudioSinkInfo { reflector_: Reflector::new(), kind };
        reflect_dom_object(cx, Box::new(info), global)
    }
}

impl AudioSinkInfoMethods<crate::DomTypeHolder> for AudioSinkInfo {
    /// <https://webaudio.github.io/web-audio-api/#dom-audiosinkinfo-type>
    fn Type(&self) -> AudioSinkType {
        self.kind
    }
}
