/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::rust::MutableHandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use servo_base::id::PipelineId;
use servo_constellation_traits::StructuredSerializedData;
use servo_constellation_traits::navigation_entries::{
    NavigationEntry, NavigationEntryId, NavigationState,
};
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::NavigationBinding::NavigationHistoryEntryMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::eventtarget::EventTarget;
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigationhistoryentry>
#[dom_struct]
pub(crate) struct NavigationHistoryEntry {
    eventtarget: EventTarget,
    window: Dom<Window>,
    #[no_trace]
    #[ignore_malloc_size_of = "small"]
    id: NavigationEntryId,
    #[no_trace]
    url: ServoUrl,
    #[no_trace]
    document: PipelineId,
    state: DomRefCell<NavigationState>,
    /// The place in the list of the `Navigation`, or -1 without one.
    index: Cell<i64>,
}

impl NavigationHistoryEntry {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        entry: NavigationEntry,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                eventtarget: EventTarget::new_inherited(),
                window: Dom::from_ref(window),
                id: entry.id,
                url: entry.url,
                document: entry.document,
                state: DomRefCell::new(entry.state),
                index: Cell::new(-1),
            }),
            window,
        )
    }

    pub(crate) fn entry_id(&self) -> NavigationEntryId {
        self.id
    }

    pub(crate) fn url(&self) -> &ServoUrl {
        &self.url
    }

    pub(crate) fn state(&self) -> NavigationState {
        self.state.borrow().clone()
    }

    pub(crate) fn set_state(&self, state: NavigationState) {
        *self.state.borrow_mut() = state;
    }

    pub(crate) fn set_index(&self, index: i64) {
        self.index.set(index);
    }

    pub(crate) fn is_same_document(&self) -> bool {
        self.document == self.window.pipeline_id()
    }

    fn is_there(&self) -> bool {
        self.window.Document().is_fully_active()
    }
}

/// `StructuredDeserialize()` of what was kept with an entry.
pub(crate) fn read_state(
    cx: &mut JSContext,
    window: &Window,
    state: &NavigationState,
    mut retval: MutableHandleValue,
) -> ErrorResult {
    retval.set(UndefinedValue());
    if let Some(serialized) = state {
        let data = StructuredSerializedData {
            serialized: serialized.clone(),
            ..Default::default()
        };
        structuredclone::read(cx, window.as_global_scope(), data, retval)?;
    }
    Ok(())
}

impl NavigationHistoryEntryMethods<crate::DomTypeHolder> for NavigationHistoryEntry {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-url>
    fn GetUrl(&self) -> Option<USVString> {
        if !self.is_there() {
            return Some(USVString(String::new()));
        }
        Some(USVString(self.url.as_str().to_owned()))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-key>
    fn Key(&self) -> DOMString {
        if !self.is_there() {
            return DOMString::new();
        }
        DOMString::from(self.id.key.to_string())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-id>
    fn Id(&self) -> DOMString {
        if !self.is_there() {
            return DOMString::new();
        }
        DOMString::from(self.id.id.to_string())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-index>
    fn Index(&self) -> i64 {
        if self.is_there() { self.index.get() } else { -1 }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-samedocument>
    fn SameDocument(&self) -> bool {
        self.is_there() && self.is_same_document()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationhistoryentry-getstate>
    fn GetState(&self, cx: &mut JSContext, mut retval: MutableHandleValue) -> ErrorResult {
        if !self.is_there() {
            retval.set(UndefinedValue());
            return Ok(());
        }
        read_state(cx, &self.window, &self.state(), retval)
    }

    // <https://html.spec.whatwg.org/multipage/#handler-navigationhistoryentry-ondispose>
    event_handler!(dispose, GetOndispose, SetOndispose);
}
