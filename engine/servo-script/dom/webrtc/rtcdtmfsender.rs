/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::time::Duration;

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_calls::Kind;
use script_bindings::reflector::reflect_dom_object;
use timers::TimerEventRequest;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::RTCDTMFSenderBinding::RTCDTMFSenderMethods;
use crate::dom::bindings::codegen::Bindings::RTCDTMFToneChangeEventBinding::RTCDTMFToneChangeEventInit;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::rtcdtmftonechangeevent::RTCDTMFToneChangeEvent;
use crate::dom::rtcrtpsender::RTCRtpSender;
use crate::dom::window::Window;

/// In the order of the numbers that go through the network.
const TONES: &str = "0123456789*#ABCD";
const COMMA: Duration = Duration::from_secs(2);
const MOST_TONES: usize = 10_000;

/// Plays the tones of telephone keys to the other side.
#[dom_struct]
pub(crate) struct RTCDTMFSender {
    eventtarget: EventTarget,
    sender: Dom<RTCRtpSender>,
    tones: RefCell<String>,
    duration: Cell<u32>,
    gap: Cell<u32>,
    /// A tone is playing, or the pause after it.
    is_playing: Cell<bool>,
}

impl RTCDTMFSender {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        sender: &RTCRtpSender,
    ) -> DomRoot<RTCDTMFSender> {
        let dtmf = Box::new(RTCDTMFSender {
            eventtarget: EventTarget::new_inherited(),
            sender: Dom::from_ref(sender),
            tones: Default::default(),
            duration: Cell::new(100),
            gap: Cell::new(70),
            is_playing: Cell::new(false),
        });
        reflect_dom_object(cx, dtmf, window)
    }

    fn play_after(&self, pause: Duration) {
        self.is_playing.set(true);
        let this = Trusted::new(self);
        let global = self.global();
        let task_source = global.task_manager().networking_task_source().to_sendable();
        global.schedule_timer(TimerEventRequest {
            // Timers cannot be set while one runs, so this is a task.
            callback: Box::new(move || {
                let this = this.clone();
                task_source.queue(task!(next_tone: move |cx| {
                    this.root().play_next(cx);
                }));
            }),
            duration: pause,
        });
    }

    /// <https://w3c.github.io/webrtc-pc/#dfn-dtmf-playout-task-steps>
    fn play_next(&self, cx: &mut JSContext) {
        self.is_playing.set(false);
        let connection = self.sender.connection();
        let sending = connection.peer().sending(self.sender.id());
        let Some(sending) = sending else { return };
        let tone = {
            let mut tones = self.tones.borrow_mut();
            (!tones.is_empty()).then(|| tones.remove(0))
        };
        match tone {
            None => {},
            Some(',') => self.play_after(COMMA),
            Some(tone) => {
                let duration = Duration::from_millis(self.duration.get().into());
                if let Some(event) = TONES.find(tone) {
                    let handle = connection.peer().handle().clone();
                    handle.send_tone(sending.mid, event as u8, duration);
                }
                self.play_after(duration + Duration::from_millis(self.gap.get().into()));
            },
        }
        let mut init = RTCDTMFToneChangeEventInit::empty();
        init.parent = EventInit::empty();
        init.tone = tone.map(String::from).unwrap_or_default().into();
        let window = self.global();
        let window = window.as_window();
        let event = RTCDTMFToneChangeEvent::new(cx, window, None, atom!("tonechange"), &init);
        event.upcast::<Event>().fire(cx, self.upcast());
    }
}

impl RTCDTMFSenderMethods<crate::DomTypeHolder> for RTCDTMFSender {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtmfsender-insertdtmf>
    fn InsertDTMF(&self, tones: DOMString, duration: u32, gap: u32) -> ErrorResult {
        if !self.CanInsertDTMF() {
            let message = "No tones can be sent now";
            return Err(Error::InvalidState(Some(message.to_owned())));
        }
        let tones = tones.to_string().to_ascii_uppercase();
        if tones.len() > MOST_TONES || !tones.chars().all(|c| c == ',' || TONES.contains(c)) {
            return Err(Error::InvalidCharacter(None));
        }
        self.duration.set(duration.clamp(40, 6000));
        self.gap.set(gap.clamp(30, 6000));
        let is_empty = tones.is_empty();
        *self.tones.borrow_mut() = tones;
        if !is_empty && !self.is_playing.get() {
            self.play_after(Duration::ZERO);
        }
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtmfsender-caninsertdtmf>
    fn CanInsertDTMF(&self) -> bool {
        use sanderling_calls::CodecName::TelephoneEvent;
        let sending = self.sender.connection().peer().sending(self.sender.id());
        self.sender.kind() == Kind::Audio &&
            self.sender.track().is_some() &&
            sending.is_some_and(|sending| {
                sending.codecs.iter().any(|known| known.codec.name == TelephoneEvent)
            })
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtmfsender-tonebuffer>
    fn ToneBuffer(&self) -> DOMString {
        self.tones.borrow().as_str().into()
    }

    event_handler!(tonechange, GetOntonechange, SetOntonechange);
}
