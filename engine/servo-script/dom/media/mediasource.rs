/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling. What a page appends goes into [`Store`], from which the player reads.

use std::cell::Cell;
use std::sync::Arc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use sanderling_media::{MediaSource as Store, Type, parser};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::{
    EndOfStreamError, MediaSourceMethods, ReadyState,
};
use crate::dom::bindings::codegen::Bindings::SourceBufferListBinding::SourceBufferListMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::sourcebufferlist::SourceBufferList;
use crate::dom::window::Window;

/// <https://w3c.github.io/media-source/#mediasource>
#[dom_struct]
pub(crate) struct MediaSource {
    eventtarget: EventTarget,
    ready_state: Cell<ReadyState>,
    duration: Cell<f64>,
    live_seekable_range: Cell<Option<(f64, f64)>>,
    source_buffers: MutNullableDom<SourceBufferList>,
    active_source_buffers: MutNullableDom<SourceBufferList>,
    /// The element that plays this, while it is not closed.
    element: MutNullableDom<HTMLMediaElement>,
    /// There is one while it is not closed.
    #[conditional_malloc_size_of]
    #[no_trace]
    store: DomRefCell<Option<Arc<Store>>>,
}

fn invalid_state(reason: &str) -> Error {
    Error::InvalidState(Some(reason.into()))
}

impl MediaSource {
    fn new_inherited() -> Self {
        Self {
            eventtarget: EventTarget::new_inherited(),
            ready_state: Cell::new(ReadyState::Closed),
            duration: Cell::new(f64::NAN),
            live_seekable_range: Default::default(),
            source_buffers: Default::default(),
            active_source_buffers: Default::default(),
            element: Default::default(),
            store: Default::default(),
        }
    }

    pub(crate) fn duration(&self) -> f64 {
        self.duration.get()
    }

    pub(crate) fn live_seekable_range(&self) -> Option<(f64, f64)> {
        self.live_seekable_range.get()
    }

    pub(crate) fn element(&self) -> Option<DomRoot<HTMLMediaElement>> {
        self.element.get()
    }

    pub(crate) fn is_ended(&self) -> bool {
        self.ready_state.get() == ReadyState::Ended
    }

    pub(crate) fn has(&self, buffer: &SourceBuffer) -> bool {
        self.source_buffers.get().is_some_and(|buffers| buffers.contains(buffer))
    }

    /// <https://w3c.github.io/media-source/#mediasource-attach>
    ///
    /// Gives nothing if it is attached already.
    pub(crate) fn attach(&self, element: &HTMLMediaElement) -> Option<Arc<Store>> {
        if self.ready_state.get() != ReadyState::Closed {
            return None;
        }
        let store = Arc::new(Store::new());
        *self.store.borrow_mut() = Some(store.clone());
        self.element.set(Some(element));
        self.ready_state.set(ReadyState::Open);
        self.queue_event(atom!("sourceopen"));
        Some(store)
    }

    /// <https://w3c.github.io/media-source/#mediasource-detach>
    pub(crate) fn detach(&self) {
        if self.ready_state.replace(ReadyState::Closed) == ReadyState::Closed {
            return;
        }
        self.duration.set(f64::NAN);
        self.live_seekable_range.set(None);
        self.element.set(None);
        for buffers in [&self.active_source_buffers, &self.source_buffers] {
            let Some(buffers) = buffers.get() else {
                continue;
            };
            while let Some(buffer) = buffers.first() {
                buffer.stop_updating();
                buffers.remove(&buffer);
            }
        }
        *self.store.borrow_mut() = None;
        self.queue_event(atom!("sourceclose"));
    }

    /// Something is about to be appended or removed after the end was announced.
    pub(crate) fn reopen(&self) {
        if self.is_ended() {
            self.ready_state.set(ReadyState::Open);
            if let Some(store) = &*self.store.borrow() {
                store.set_ended(false);
            }
            self.queue_event(atom!("sourceopen"));
        }
    }

    /// <https://w3c.github.io/media-source/#dfn-duration-change>
    pub(crate) fn change_duration(&self, duration: f64) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let duration = duration.max(store.highest_end());
        if self.duration.replace(duration) == duration {
            return;
        }
        store.set_duration(duration);
        if let Some(element) = self.element.get() {
            element.media_source_duration_changed(duration);
        }
    }

    /// <https://w3c.github.io/media-source/#dfn-end-of-stream>
    pub(crate) fn end(&self, cx: &mut JSContext, error: Option<EndOfStreamError>) {
        self.ready_state.set(ReadyState::Ended);
        self.queue_event(atom!("sourceended"));
        match error {
            None => {
                let store = self.store.borrow().clone();
                if let Some(store) = store {
                    let end = store.highest_end();
                    self.change_duration(end);
                    store.set_ended(true);
                }
            },
            Some(error) => {
                if let Some(element) = self.element.get() {
                    element.media_source_failed(cx, error);
                }
            },
        }
    }

    /// The first time that it is known what is in this buffer.
    pub(crate) fn buffer_started(&self, cx: &mut JSContext, buffer: &SourceBuffer, duration: f64) {
        if self.duration.get().is_nan() {
            self.change_duration(duration);
        }
        self.ActiveSourceBuffers(cx).add(buffer);
    }

    fn queue_event(&self, name: Atom) {
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue_simple_event(self.upcast(), name);
    }

    fn check_is_open(&self) -> ErrorResult {
        if self.ready_state.get() != ReadyState::Open {
            return Err(invalid_state("The media source is not open"));
        }
        Ok(())
    }

    fn check_is_quiet(&self) -> ErrorResult {
        if self.source_buffers.get().is_some_and(|buffers| buffers.any_updating()) {
            return Err(invalid_state("A source buffer is still updating"));
        }
        Ok(())
    }
}

impl MediaSourceMethods<crate::DomTypeHolder> for MediaSource {
    /// <https://w3c.github.io/media-source/#dom-mediasource-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<MediaSource> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited()), window, proto)
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-sourcebuffers>
    fn SourceBuffers(&self, cx: &mut JSContext) -> DomRoot<SourceBufferList> {
        self.source_buffers
            .or_init(|| SourceBufferList::new(cx, self.global().as_window()))
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-activesourcebuffers>
    fn ActiveSourceBuffers(&self, cx: &mut JSContext) -> DomRoot<SourceBufferList> {
        self.active_source_buffers
            .or_init(|| SourceBufferList::new(cx, self.global().as_window()))
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-readystate>
    fn ReadyState(&self) -> ReadyState {
        self.ready_state.get()
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-duration>
    fn Duration(&self) -> f64 {
        self.duration.get()
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-duration>
    fn SetDuration(&self, duration: f64) -> ErrorResult {
        if duration.is_nan() || duration < 0.0 {
            return Err(Error::Type(c"The duration is not a positive number".into()));
        }
        self.check_is_open()?;
        self.check_is_quiet()?;
        self.change_duration(duration);
        Ok(())
    }

    // <https://w3c.github.io/media-source/#dom-mediasource-onsourceopen>
    event_handler!(sourceopen, GetOnsourceopen, SetOnsourceopen);

    // <https://w3c.github.io/media-source/#dom-mediasource-onsourceended>
    event_handler!(sourceended, GetOnsourceended, SetOnsourceended);

    // <https://w3c.github.io/media-source/#dom-mediasource-onsourceclose>
    event_handler!(sourceclose, GetOnsourceclose, SetOnsourceclose);

    /// <https://w3c.github.io/media-source/#dom-mediasource-addsourcebuffer>
    fn AddSourceBuffer(
        &self,
        cx: &mut JSContext,
        type_: DOMString,
    ) -> Fallible<DomRoot<SourceBuffer>> {
        if type_.is_empty() {
            return Err(Error::Type(c"The type is empty".into()));
        }
        let kind = Type::parse(&type_.str());
        let Some(parser) = parser(&kind.container).filter(|_| kind.can_append()) else {
            return Err(Error::NotSupported(Some("The type is not supported".into())));
        };
        self.check_is_open()?;
        let store = self.store.borrow().clone();
        let store = store.ok_or_else(|| invalid_state("The media source is not open"))?;
        // One for sound and one for pictures is all that the player takes.
        let buffers = self.SourceBuffers(cx);
        if buffers.Length() >= 2 {
            return Err(Error::QuotaExceeded {
                quota: None,
                requested: None,
            });
        }
        let id = store.add_buffer(parser);
        let buffer = SourceBuffer::new(cx, self.global().as_window(), self, store, id);
        buffers.add(&buffer);
        Ok(buffer)
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-removesourcebuffer>
    fn RemoveSourceBuffer(&self, buffer: &SourceBuffer) -> ErrorResult {
        if !self.has(buffer) {
            return Err(Error::NotFound(Some("The source buffer is not in the list".into())));
        }
        buffer.abort_update();
        for buffers in [&self.active_source_buffers, &self.source_buffers] {
            if let Some(buffers) = buffers.get() {
                buffers.remove(buffer);
            }
        }
        buffer.forget();
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-endofstream>
    fn EndOfStream(&self, cx: &mut JSContext, error: Option<EndOfStreamError>) -> ErrorResult {
        self.check_is_open()?;
        self.check_is_quiet()?;
        self.end(cx, error);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-setliveseekablerange>
    fn SetLiveSeekableRange(&self, start: Finite<f64>, end: Finite<f64>) -> ErrorResult {
        self.check_is_open()?;
        if *start < 0.0 || *start > *end {
            return Err(Error::Type(c"This is not a range".into()));
        }
        self.live_seekable_range.set(Some((*start, *end)));
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-clearliveseekablerange>
    fn ClearLiveSeekableRange(&self) -> ErrorResult {
        self.check_is_open()?;
        self.live_seekable_range.set(None);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-mediasource-istypesupported>
    fn IsTypeSupported(_: &Window, type_: DOMString) -> bool {
        Type::parse(&type_.str()).can_append()
    }
}
