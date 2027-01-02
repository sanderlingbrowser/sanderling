/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ptr;

use dom_struct::dom_struct;
use encoding_rs::UTF_8;
use js::context::JSContext;
use js::jsapi::JSObject;
use js::rust::MutableHandleValue;
use js::rust::wrappers2::JS_ParseJSON;
use js::typedarray::{ArrayBufferU8, HeapArrayBuffer, HeapUint8Array, Uint8};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::trace::RootedTraceableBox;
use servo_constellation_traits::BlobImpl;

use crate::dom::bindings::buffer_source::create_buffer_source;
use crate::dom::bindings::codegen::Bindings::PushMessageDataBinding::PushMessageDataMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::USVString;
use crate::dom::blob::Blob;
use crate::dom::globalscope::GlobalScope;

/// Added for Sanderling: <https://w3c.github.io/push-api/#pushmessagedata-interface>
#[dom_struct]
pub(crate) struct PushMessageData {
    reflector_: Reflector,
    bytes: Vec<u8>,
}

impl PushMessageData {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        bytes: Vec<u8>,
    ) -> DomRoot<PushMessageData> {
        let data = PushMessageData {
            reflector_: Reflector::new(),
            bytes,
        };
        reflect_dom_object(cx, Box::new(data), global)
    }
}

impl PushMessageDataMethods<crate::DomTypeHolder> for PushMessageData {
    /// <https://w3c.github.io/push-api/#dom-pushmessagedata-arraybuffer>
    fn ArrayBuffer(&self, cx: &mut JSContext) -> Fallible<RootedTraceableBox<HeapArrayBuffer>> {
        rooted!(&in(cx) let mut object = ptr::null_mut::<JSObject>());
        create_buffer_source::<ArrayBufferU8>(cx, &self.bytes, object.handle_mut())
            .map_err(|_| Error::JSFailed)
    }

    /// <https://w3c.github.io/push-api/#dom-pushmessagedata-blob>
    fn Blob(&self, cx: &mut JSContext) -> DomRoot<Blob> {
        let blob = BlobImpl::new_from_bytes(self.bytes.clone(), String::new());
        Blob::new(cx, &self.global(), blob)
    }

    /// <https://w3c.github.io/push-api/#dom-pushmessagedata-bytes>
    fn Bytes(&self, cx: &mut JSContext) -> Fallible<RootedTraceableBox<HeapUint8Array>> {
        rooted!(&in(cx) let mut object = ptr::null_mut::<JSObject>());
        create_buffer_source::<Uint8>(cx, &self.bytes, object.handle_mut())
            .map_err(|_| Error::JSFailed)
    }

    /// <https://w3c.github.io/push-api/#dom-pushmessagedata-json>
    #[expect(unsafe_code)]
    fn Json(&self, cx: &mut JSContext, retval: MutableHandleValue) -> Fallible<()> {
        let text: Vec<u16> = UTF_8.decode_with_bom_removal(&self.bytes).0.encode_utf16().collect();
        let is_fine = unsafe { JS_ParseJSON(cx, text.as_ptr(), text.len() as u32, retval) };
        is_fine.then_some(()).ok_or(Error::JSFailed)
    }

    /// <https://w3c.github.io/push-api/#dom-pushmessagedata-text>
    fn Text(&self) -> USVString {
        USVString(UTF_8.decode_with_bom_removal(&self.bytes).0.into_owned())
    }
}
