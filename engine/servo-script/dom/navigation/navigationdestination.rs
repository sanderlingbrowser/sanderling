/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::MutableHandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_constellation_traits::navigation_entries::NavigationState;
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationDestinationMethods, NavigationHistoryEntryMethods,
};
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::navigationhistoryentry::{NavigationHistoryEntry, read_state};
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigationdestination>
#[dom_struct]
pub(crate) struct NavigationDestination {
    reflector_: Reflector,
    window: Dom<Window>,
    #[no_trace]
    url: DomRefCell<ServoUrl>,
    /// Where a traversal goes.
    entry: Option<Dom<NavigationHistoryEntry>>,
    state: DomRefCell<NavigationState>,
    is_same_document: bool,
}

impl NavigationDestination {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        url: ServoUrl,
        entry: Option<&NavigationHistoryEntry>,
        state: NavigationState,
        is_same_document: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                window: Dom::from_ref(window),
                url: DomRefCell::new(url),
                entry: entry.map(Dom::from_ref),
                state: DomRefCell::new(state),
                is_same_document,
            }),
            window,
        )
    }

    pub(crate) fn url(&self) -> ServoUrl {
        self.url.borrow().clone()
    }

    pub(crate) fn set_url(&self, url: ServoUrl) {
        *self.url.borrow_mut() = url;
    }

    pub(crate) fn state(&self) -> NavigationState {
        self.state.borrow().clone()
    }

    pub(crate) fn set_state(&self, state: NavigationState) {
        *self.state.borrow_mut() = state;
    }

    pub(crate) fn entry(&self) -> Option<&NavigationHistoryEntry> {
        self.entry.as_deref()
    }

    pub(crate) fn is_same_document(&self) -> bool {
        self.is_same_document
    }
}

impl NavigationDestinationMethods<crate::DomTypeHolder> for NavigationDestination {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-url>
    fn Url(&self) -> USVString {
        USVString(self.url.borrow().as_str().to_owned())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-key>
    fn Key(&self) -> DOMString {
        self.entry.as_ref().map(|entry| entry.Key()).unwrap_or_default()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-id>
    fn Id(&self) -> DOMString {
        self.entry.as_ref().map(|entry| entry.Id()).unwrap_or_default()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-index>
    fn Index(&self) -> i64 {
        self.entry.as_ref().map_or(-1, |entry| entry.Index())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-samedocument>
    fn SameDocument(&self) -> bool {
        self.is_same_document
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationdestination-getstate>
    fn GetState(&self, cx: &mut JSContext, retval: MutableHandleValue) -> ErrorResult {
        read_state(cx, &self.window, &self.state.borrow().clone(), retval)
    }
}
