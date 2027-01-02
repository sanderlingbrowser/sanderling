/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::ptr;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::JSObject;
use js::jsval::UndefinedValue;
use js::rust::CustomAutoRooterGuard;
use js::typedarray::{ArrayBuffer, ArrayBufferU8, ArrayBufferView};
use sanderling_calls::{ChannelId, ChannelOptions, Reliability};
use script_bindings::reflector::reflect_dom_object;
use servo_constellation_traits::BlobImpl;

use crate::dom::bindings::buffer_source::create_buffer_source;
use crate::dom::bindings::codegen::Bindings::RTCDataChannelBinding::{
    RTCDataChannelMethods, RTCDataChannelState,
};
use crate::dom::bindings::codegen::Bindings::RTCErrorBinding::{RTCErrorDetailType, RTCErrorInit};
use crate::dom::bindings::codegen::Bindings::WebSocketBinding::BinaryType;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::USVString;
use crate::dom::blob::Blob;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::messageevent::MessageEvent;
use crate::dom::pagecalls::error_of;
use crate::dom::rtcerror::RTCError;
use crate::dom::rtcerrorevent::RTCErrorEvent;
use crate::dom::rtcpeerconnection::RTCPeerConnection;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCDataChannel {
    eventtarget: EventTarget,
    connection: Dom<RTCPeerConnection>,
    #[no_trace]
    #[ignore_malloc_size_of = "is only a number"]
    channel: ChannelId,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-calls"]
    options: ChannelOptions,
    /// Known when it opens.
    id: Cell<Option<u16>>,
    state: Cell<RTCDataChannelState>,
    buffered: Cell<usize>,
    low_threshold: Cell<u32>,
    binary_type: Cell<BinaryType>,
}

impl RTCDataChannel {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        connection: &RTCPeerConnection,
        channel: ChannelId,
        options: ChannelOptions,
    ) -> DomRoot<RTCDataChannel> {
        let made = Box::new(RTCDataChannel {
            eventtarget: EventTarget::new_inherited(),
            connection: Dom::from_ref(connection),
            channel,
            id: Cell::new(options.negotiated),
            options,
            state: Cell::new(RTCDataChannelState::Connecting),
            buffered: Cell::new(0),
            low_threshold: Cell::new(0),
            binary_type: Cell::new(BinaryType::Arraybuffer),
        });
        reflect_dom_object(cx, made, window)
    }

    pub(crate) fn channel(&self) -> ChannelId {
        self.channel
    }

    pub(crate) fn options(&self) -> &ChannelOptions {
        &self.options
    }

    pub(crate) fn state(&self) -> RTCDataChannelState {
        self.state.get()
    }

    fn fire(&self, cx: &mut JSContext, name: stylo_atoms::Atom) {
        self.upcast::<EventTarget>().fire_event(cx, name);
    }

    /// The other side made it, and the page is about to hear of it.
    pub(crate) fn came(&self, id: u16) {
        self.id.set(Some(id));
        self.state.set(RTCDataChannelState::Open);
    }

    pub(crate) fn opened(&self, cx: &mut JSContext, id: u16) {
        self.id.set(Some(id));
        if self.state.get() == RTCDataChannelState::Connecting {
            self.state.set(RTCDataChannelState::Open);
        }
        if self.state.get() == RTCDataChannelState::Open {
            self.fire(cx, atom!("open"));
        }
    }

    pub(crate) fn sent(&self, cx: &mut JSContext, bytes: usize) {
        let before = self.buffered.get();
        let after = before.saturating_sub(bytes);
        self.buffered.set(after);
        let threshold = self.low_threshold.get() as usize;
        if before > threshold &&
            after <= threshold &&
            self.state.get() != RTCDataChannelState::Closed
        {
            self.fire(cx, atom!("bufferedamountlow"));
        }
    }

    /// By `close()` of the connection: only the state, and the caller lets `closed` follow.
    pub(crate) fn cut(&self) -> bool {
        self.state.replace(RTCDataChannelState::Closed) != RTCDataChannelState::Closed
    }

    pub(crate) fn tell_closed(&self, cx: &mut JSContext) {
        self.fire(cx, atom!("close"));
    }

    pub(crate) fn closed(&self, cx: &mut JSContext, error: Option<String>) {
        if self.state.get() == RTCDataChannelState::Open {
            self.state.set(RTCDataChannelState::Closing);
            self.fire(cx, atom!("closing"));
        }
        if !self.cut() {
            return;
        }
        if let Some(message) = error {
            let global = self.global();
            let window = global.as_window();
            let init = RTCErrorInit {
                errorDetail: RTCErrorDetailType::Data_channel_failure,
                httpRequestStatusCode: None,
                receivedAlert: None,
                sctpCauseCode: None,
                sdpLineNumber: None,
                sentAlert: None,
            };
            let error = RTCError::new(cx, window, &init, message.into());
            let event = RTCErrorEvent::new(cx, window, atom!("error"), false, false, &error);
            event.upcast::<Event>().fire(cx, self.upcast());
        }
        self.tell_closed(cx);
    }

    /// <https://w3c.github.io/webrtc-pc/#dfn-receive-a-message>
    pub(crate) fn received(&self, cx: &mut JSContext, is_binary: bool, data: Vec<u8>) {
        if self.state.get() != RTCDataChannelState::Open {
            return;
        }
        let global = self.global();
        rooted!(&in(cx) let mut message = UndefinedValue());
        match (is_binary, self.binary_type.get()) {
            (false, _) => {
                String::from_utf8_lossy(&data).into_owned().to_jsval(cx, message.handle_mut());
            },
            (true, BinaryType::Blob) => {
                let blob = BlobImpl::new_from_bytes(data, String::new());
                Blob::new(cx, &global, blob).to_jsval(cx, message.handle_mut());
            },
            (true, BinaryType::Arraybuffer) => {
                rooted!(&in(cx) let mut buffer = ptr::null_mut::<JSObject>());
                if create_buffer_source::<ArrayBufferU8>(cx, &data, buffer.handle_mut()).is_err() {
                    return;
                }
                (*buffer).to_jsval(cx, message.handle_mut());
            },
        }
        MessageEvent::dispatch_jsval(
            cx,
            self.upcast(),
            &global,
            message.handle(),
            Some(global.origin().immutable().ascii_serialization().as_ref()),
            None,
            vec![],
        );
    }

    /// <https://w3c.github.io/webrtc-pc/#dfn-send-data-steps>
    fn send(&self, is_binary: bool, length: usize, get: impl FnOnce() -> Vec<u8>) -> ErrorResult {
        if self.state.get() != RTCDataChannelState::Open {
            return Err(Error::InvalidState(Some("The channel is not open".to_owned())));
        }
        let handle = {
            let peer = self.connection.peer();
            if length > peer.largest_message() as usize {
                return Err(Error::Type(c"The message is larger than maxMessageSize".to_owned()));
            }
            peer.handle().clone()
        };
        handle.send(self.channel, is_binary, get()).map_err(error_of)?;
        self.buffered.set(self.buffered.get() + length);
        Ok(())
    }
}

impl RTCDataChannelMethods<crate::DomTypeHolder> for RTCDataChannel {
    event_handler!(open, GetOnopen, SetOnopen);
    event_handler!(bufferedamountlow, GetOnbufferedamountlow, SetOnbufferedamountlow);
    event_handler!(error, GetOnerror, SetOnerror);
    event_handler!(closing, GetOnclosing, SetOnclosing);
    event_handler!(close, GetOnclose, SetOnclose);
    event_handler!(message, GetOnmessage, SetOnmessage);

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-label>
    fn Label(&self) -> USVString {
        USVString(self.options.label.clone())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-ordered>
    fn Ordered(&self) -> bool {
        self.options.ordered
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-maxpacketlifetime>
    fn GetMaxPacketLifeTime(&self) -> Option<u16> {
        match self.options.reliability {
            Reliability::MaxPacketLifeTime(time) => Some(time),
            _ => None,
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-maxretransmits>
    fn GetMaxRetransmits(&self) -> Option<u16> {
        match self.options.reliability {
            Reliability::MaxRetransmits(count) => Some(count),
            _ => None,
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-protocol>
    fn Protocol(&self) -> USVString {
        USVString(self.options.protocol.clone())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-negotiated>
    fn Negotiated(&self) -> bool {
        self.options.negotiated.is_some()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-id>
    fn GetId(&self) -> Option<u16> {
        self.id.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-readystate>
    fn ReadyState(&self) -> RTCDataChannelState {
        self.state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-bufferedamount>
    fn BufferedAmount(&self) -> u32 {
        self.buffered.get().min(u32::MAX as usize) as u32
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-bufferedamountlowthreshold>
    fn BufferedAmountLowThreshold(&self) -> u32 {
        self.low_threshold.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-bufferedamountlowthreshold>
    fn SetBufferedAmountLowThreshold(&self, value: u32) {
        self.low_threshold.set(value);
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-close>
    fn Close(&self) {
        use RTCDataChannelState::{Closed, Closing};
        if matches!(self.state.get(), Closing | Closed) {
            return;
        }
        self.state.set(Closing);
        self.connection.peer().handle().close_channel(self.channel);
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-binarytype>
    fn BinaryType(&self) -> BinaryType {
        self.binary_type.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-datachannel-binarytype>
    fn SetBinaryType(&self, value: BinaryType) {
        self.binary_type.set(value);
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-send>
    fn Send(&self, data: USVString) -> ErrorResult {
        self.send(false, data.0.len(), || data.0.clone().into_bytes())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-send!overload-1>
    fn Send_(&self, data: &Blob) -> ErrorResult {
        let bytes = data.get_bytes().map_err(|()| Error::NotReadable(None))?;
        self.send(true, bytes.len(), || bytes)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-send!overload-2>
    fn Send__(&self, data: CustomAutoRooterGuard<ArrayBuffer>) -> ErrorResult {
        self.send(true, data.len(), || data.to_vec().unwrap_or_default())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdatachannel-send!overload-3>
    fn Send___(&self, data: CustomAutoRooterGuard<ArrayBufferView>) -> ErrorResult {
        self.send(true, data.len(), || data.to_vec().unwrap_or_default())
    }
}
