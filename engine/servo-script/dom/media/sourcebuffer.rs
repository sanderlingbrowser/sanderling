/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use std::cell::Cell;
use std::sync::Arc;

use bytes::Bytes;
use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_media::{AppendError, MediaSource as Store, Type, parser, protection};
use script_bindings::reflector::reflect_dom_object;
use stylo_atoms::Atom;

use crate::dom::bindings::buffer_source::get_buffer_source_slice;
use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::EndOfStreamError;
use crate::dom::bindings::codegen::Bindings::SourceBufferBinding::{
    AppendMode, SourceBufferMethods,
};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediasource::MediaSource;
use crate::dom::timeranges::{TimeRanges, TimeRangesContainer};
use crate::dom::window::Window;

/// <https://w3c.github.io/media-source/#sourcebuffer>
#[dom_struct]
pub(crate) struct SourceBuffer {
    eventtarget: EventTarget,
    media_source: Dom<MediaSource>,
    #[ignore_malloc_size_of = "The MediaSource counts it"]
    #[no_trace]
    store: Arc<Store>,
    /// Which buffer of the store this is.
    id: u64,
    mode: Cell<AppendMode>,
    updating: Cell<bool>,
    /// Whether the update takes something away.
    removing: Cell<bool>,
    /// Counts the updates, so that one that was aborted can be told from the current one.
    update: Cell<u32>,
    window_start: Cell<f64>,
    window_end: Cell<f64>,
}

fn invalid_state(reason: &str) -> Error {
    Error::InvalidState(Some(reason.into()))
}

/// What an update does to the store.
enum Update {
    Append(Bytes),
    Remove(f64, f64),
}

impl SourceBuffer {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        media_source: &MediaSource,
        store: Arc<Store>,
        id: u64,
    ) -> DomRoot<Self> {
        let buffer = Self {
            eventtarget: EventTarget::new_inherited(),
            media_source: Dom::from_ref(media_source),
            store,
            id,
            mode: Cell::new(AppendMode::Segments),
            updating: Cell::new(false),
            removing: Cell::new(false),
            update: Cell::new(0),
            window_start: Cell::new(0.0),
            window_end: Cell::new(f64::INFINITY),
        };
        reflect_dom_object(cx, Box::new(buffer), window)
    }

    pub(crate) fn is_updating(&self) -> bool {
        self.updating.get()
    }

    /// Whatever was still to be done is not done any more.
    pub(crate) fn stop_updating(&self) {
        self.updating.set(false);
        self.update.set(self.update.get() + 1);
    }

    /// As [`Self::stop_updating`], and tells the page.
    pub(crate) fn abort_update(&self) {
        if self.updating.get() {
            self.stop_updating();
            self.queue_event(atom!("abort"));
            self.queue_event(atom!("updateend"));
        }
    }

    /// Frees what was appended.
    pub(crate) fn forget(&self) {
        self.store.remove_buffer(self.id);
    }

    fn queue_event(&self, name: Atom) {
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue_simple_event(self.upcast(), name);
    }

    fn check_is_attached(&self) -> ErrorResult {
        if !self.media_source.has(self) {
            return Err(invalid_state("The source buffer has been removed"));
        }
        Ok(())
    }

    fn check_is_usable(&self) -> ErrorResult {
        self.check_is_attached()?;
        if self.updating.get() {
            return Err(invalid_state("The source buffer is still updating"));
        }
        Ok(())
    }

    fn check_is_between_segments(&self) -> ErrorResult {
        if self.store.in_segment(self.id) {
            return Err(invalid_state("Only a part of a segment has been appended"));
        }
        Ok(())
    }

    fn start(&self, what: Update) {
        self.updating.set(true);
        self.removing.set(matches!(what, Update::Remove(..)));
        let update = self.update.get() + 1;
        self.update.set(update);

        let this = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(update_source_buffer: move |cx| {
                let this = this.root();
                if this.update.get() == update {
                    this.upcast::<EventTarget>().fire_event(cx, atom!("updatestart"));
                }
                // A listener may have aborted it.
                if this.update.get() == update {
                    this.finish(cx, what);
                }
            }));
    }

    /// <https://w3c.github.io/media-source/#dfn-segment-parser-loop>
    /// <https://w3c.github.io/media-source/#dfn-range-removal>
    fn finish(&self, cx: &mut JSContext, what: Update) {
        let media_source = &*self.media_source;
        let result = match what {
            Update::Append(data) => {
                if let Some(protection) = protection(&data) {
                    if let Some(element) = media_source.element() {
                        element.needs_key(cx, protection.kind, Some(protection.data));
                    }
                    // A listener may have removed the buffer.
                    if !media_source.has(self) || !self.updating.get() {
                        return;
                    }
                }
                self.store.append(self.id, data)
            },
            Update::Remove(start, end) => {
                self.store.remove(self.id, start..end);
                Ok(Default::default())
            },
        };
        self.updating.set(false);
        match result {
            Ok(appended) => {
                if appended.started.is_some() {
                    let duration = appended.duration.unwrap_or(f64::INFINITY);
                    media_source.buffer_started(cx, self, duration);
                }
                if self.store.highest_end() > media_source.duration() {
                    media_source.change_duration(media_source.duration());
                }
                self.upcast::<EventTarget>().fire_event(cx, atom!("update"));
                self.upcast::<EventTarget>().fire_event(cx, atom!("updateend"));
            },
            // <https://w3c.github.io/media-source/#dfn-append-error>
            Err(_) => {
                self.store.abort(self.id);
                self.upcast::<EventTarget>().fire_event(cx, atom!("error"));
                self.upcast::<EventTarget>().fire_event(cx, atom!("updateend"));
                media_source.end(cx, Some(EndOfStreamError::Decode));
            },
        }
    }
}

impl SourceBufferMethods<crate::DomTypeHolder> for SourceBuffer {
    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-mode>
    fn Mode(&self) -> AppendMode {
        self.mode.get()
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-mode>
    fn SetMode(&self, mode: AppendMode) -> ErrorResult {
        self.check_is_usable()?;
        self.media_source.reopen();
        self.check_is_between_segments()?;
        self.store.set_sequence(self.id, mode == AppendMode::Sequence);
        self.mode.set(mode);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-updating>
    fn Updating(&self) -> bool {
        self.updating.get()
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-buffered>
    fn GetBuffered(&self, cx: &mut JSContext) -> Fallible<DomRoot<TimeRanges>> {
        self.check_is_attached()?;
        let mut ranges = TimeRangesContainer::default();
        for range in self.store.buffered(self.id) {
            let _ = ranges.add(range.start, range.end);
        }
        Ok(TimeRanges::new(cx, self.global().as_window(), ranges))
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-timestampoffset>
    fn TimestampOffset(&self) -> Finite<f64> {
        Finite::wrap(self.store.offset(self.id))
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-timestampoffset>
    fn SetTimestampOffset(&self, offset: Finite<f64>) -> ErrorResult {
        self.check_is_usable()?;
        self.media_source.reopen();
        self.check_is_between_segments()?;
        self.store.set_offset(self.id, *offset);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-appendwindowstart>
    fn AppendWindowStart(&self) -> Finite<f64> {
        Finite::wrap(self.window_start.get())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-appendwindowstart>
    fn SetAppendWindowStart(&self, start: Finite<f64>) -> ErrorResult {
        self.check_is_usable()?;
        if *start < 0.0 || *start >= self.window_end.get() {
            return Err(Error::Type(c"The start is not before the end".into()));
        }
        self.window_start.set(*start);
        self.store.set_window(self.id, *start, self.window_end.get());
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-appendwindowend>
    fn AppendWindowEnd(&self) -> f64 {
        self.window_end.get()
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-appendwindowend>
    fn SetAppendWindowEnd(&self, end: f64) -> ErrorResult {
        self.check_is_usable()?;
        if end.is_nan() || end <= self.window_start.get() {
            return Err(Error::Type(c"The end is not after the start".into()));
        }
        self.window_end.set(end);
        self.store.set_window(self.id, self.window_start.get(), end);
        Ok(())
    }

    // <https://w3c.github.io/media-source/#dom-sourcebuffer-onupdatestart>
    event_handler!(updatestart, GetOnupdatestart, SetOnupdatestart);

    // <https://w3c.github.io/media-source/#dom-sourcebuffer-onupdate>
    event_handler!(update, GetOnupdate, SetOnupdate);

    // <https://w3c.github.io/media-source/#dom-sourcebuffer-onupdateend>
    event_handler!(updateend, GetOnupdateend, SetOnupdateend);

    // <https://w3c.github.io/media-source/#dom-sourcebuffer-onerror>
    event_handler!(error, GetOnerror, SetOnerror);

    // <https://w3c.github.io/media-source/#dom-sourcebuffer-onabort>
    event_handler!(abort, GetOnabort, SetOnabort);

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-appendbuffer>
    fn AppendBuffer(&self, cx: &mut JSContext, data: ArrayBufferViewOrArrayBuffer) -> ErrorResult {
        self.check_is_usable()?;
        if self.media_source.element().is_some_and(|element| element.in_error_state()) {
            return Err(invalid_state("The media element has an error"));
        }
        self.media_source.reopen();
        let data = Bytes::copy_from_slice(get_buffer_source_slice(&data, cx.no_gc()));
        if let Err(AppendError::Full) = self.store.make_room(self.id, data.len()) {
            return Err(Error::QuotaExceeded {
                quota: None,
                requested: None,
            });
        }
        self.start(Update::Append(data));
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-abort>
    fn Abort(&self) -> ErrorResult {
        self.check_is_attached()?;
        if self.media_source.is_ended() {
            return Err(invalid_state("The media source has ended"));
        }
        if self.updating.get() && self.removing.get() {
            return Err(invalid_state("The source buffer is removing something"));
        }
        self.abort_update();
        self.store.abort(self.id);
        self.window_start.set(0.0);
        self.window_end.set(f64::INFINITY);
        self.store.set_window(self.id, 0.0, f64::INFINITY);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-changetype>
    fn ChangeType(&self, type_: DOMString) -> ErrorResult {
        if type_.is_empty() {
            return Err(Error::Type(c"The type is empty".into()));
        }
        self.check_is_usable()?;
        let kind = Type::parse(&type_.str());
        let Some(parser) = parser(&kind.container).filter(|_| kind.can_append()) else {
            return Err(Error::NotSupported(Some("The type is not supported".into())));
        };
        self.media_source.reopen();
        self.store.abort(self.id);
        self.store.change_type(self.id, parser);
        Ok(())
    }

    /// <https://w3c.github.io/media-source/#dom-sourcebuffer-remove>
    fn Remove(&self, start: Finite<f64>, end: f64) -> ErrorResult {
        self.check_is_usable()?;
        let duration = self.media_source.duration();
        if duration.is_nan() || *start < 0.0 || *start > duration {
            return Err(Error::Type(c"The start is not within the duration".into()));
        }
        if end.is_nan() || end <= *start {
            return Err(Error::Type(c"The end is not after the start".into()));
        }
        self.media_source.reopen();
        self.start(Update::Remove(*start, end));
        Ok(())
    }
}
