/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, NullValue, UndefinedValue};
use js::rust::{HandleValue, MutableHandleValue};
use net_traits::CoreResourceMsg;
use profile_traits::generic_channel;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::GenericSend;
use servo_base::id::HistoryStateId;
use servo_constellation_traits::navigation_entries::{
    NavigationEntry, NavigationEntryId, NavigationState,
};
use servo_constellation_traits::{
    HistoryTraversalSource, NavigationHistoryBehavior, ScriptToConstellationMessage, SessionHistoryTraversalRequest,
    StructuredSerializedData, TraversalDirection,
};
use servo_url::ServoUrl;
use servo_url::origin::is_local_with_origin;
use webrender_api::units::LayoutVector2D;

use crate::dom::bindings::codegen::Bindings::HistoryBinding::{HistoryMethods, ScrollRestoration};
use crate::dom::bindings::codegen::Bindings::NavigationBinding::NavigationType;
use crate::dom::bindings::codegen::Bindings::WindowBinding::ScrollBehavior;
use crate::dom::bindings::codegen::Bindings::LocationBinding::Location_Binding::LocationMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::hashchangeevent::HashChangeEvent;
use crate::dom::navigateevent::ClassicState;
use crate::dom::navigation::navigation::{NavigateSource, Outcome};
use crate::dom::popstateevent::PopStateEvent;
use crate::dom::window::Window;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PushOrReplace {
    Push,
    Replace,
}

/// <https://html.spec.whatwg.org/multipage/#the-history-interface>
#[dom_struct]
pub(crate) struct History {
    reflector_: Reflector,
    window: Dom<Window>,
    #[ignore_malloc_size_of = "mozjs"]
    state: Heap<JSVal>,
    #[no_trace]
    state_id: Cell<Option<HistoryStateId>>,
    /// Added for Sanderling: whether going back and forward also scrolls.
    #[ignore_malloc_size_of = "small"]
    scroll_restoration: Cell<ScrollRestoration>,
    /// Added for Sanderling: how this page was scrolled at each entry of the history when the user
    /// or a script left it for another one of the same page, and `scroll_restoration` then.
    #[no_trace]
    #[ignore_malloc_size_of = "small"]
    scrolled: DomRefCell<Vec<(Option<HistoryStateId>, ServoUrl, LayoutVector2D, ScrollRestoration)>>,
}

impl History {
    pub(crate) fn new_inherited(window: &Window) -> History {
        History {
            reflector_: Reflector::new(),
            window: Dom::from_ref(window),
            state: Heap::default(),
            state_id: Cell::new(None),
            scroll_restoration: Cell::new(ScrollRestoration::Auto),
            scrolled: Default::default(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<History> {
        let dom_root = reflect_dom_object(cx, Box::new(History::new_inherited(window)), window);
        dom_root.state.set(NullValue());
        dom_root
    }
}

impl History {
    /// Added for Sanderling: keeps how the page is scrolled, before another entry becomes the
    /// current one.
    pub(crate) fn remember_scroll_position(&self) {
        let pipeline_id = self.window.pipeline_id();
        let offset = (self.window).last_scroll_offset(pipeline_id.root_scroll_id());
        let (id, url) = (self.state_id.get(), self.window.Document().url());
        let mut scrolled = self.scrolled.borrow_mut();
        scrolled.retain(|(other_id, other_url, ..)| *other_id != id || *other_url != url);
        // The history itself has a limit too, so old entries can go.
        if scrolled.len() >= 100 {
            scrolled.remove(0);
        }
        scrolled.push((id, url, offset, self.scroll_restoration.get()));
    }

    /// Added for Sanderling: the page has gone to a fragment of itself, which is an entry without a
    /// state. <https://html.spec.whatwg.org/multipage/#update-document-for-history-step-application>
    pub(crate) fn enter_fragment(
        &self,
        cx: &mut JSContext,
        url: &ServoUrl,
        push_or_replace: PushOrReplace,
        navigation_state: NavigationState,
    ) {
        let state_id = HistoryStateId::new();
        self.state_id.set(Some(state_id));
        let id = self.new_entry_id(push_or_replace);
        self.window
            .send_to_constellation(ScriptToConstellationMessage::NavigatedToFragment(
                state_id,
                url.clone(),
                match push_or_replace {
                    PushOrReplace::Push => NavigationHistoryBehavior::Push,
                    PushOrReplace::Replace => NavigationHistoryBehavior::Replace,
                },
                id,
                navigation_state.clone(),
            ));
        self.window.Document().set_url(url.clone());
        self.state.set(NullValue());
        self.tell_navigation(cx, push_or_replace, id, navigation_state);
        PopStateEvent::dispatch_jsval(
            cx,
            self.window.upcast::<EventTarget>(),
            &self.window,
            self.state.as_handle_value(),
        );
    }

    fn new_entry_id(&self, push_or_replace: PushOrReplace) -> NavigationEntryId {
        // The constellation keeps the key when an entry is replaced.
        match self.window.existing_navigation() {
            Some(navigation) if push_or_replace == PushOrReplace::Replace => {
                navigation.replacing_id()
            },
            _ => NavigationEntryId::new(),
        }
    }

    /// Added for Sanderling: tells the Navigation API of the new entry.
    fn tell_navigation(
        &self,
        cx: &mut JSContext,
        push_or_replace: PushOrReplace,
        id: NavigationEntryId,
        state: NavigationState,
    ) {
        let Some(navigation) = self.window.existing_navigation() else {
            return;
        };
        let kind = match push_or_replace {
            PushOrReplace::Push => NavigationType::Push,
            PushOrReplace::Replace => NavigationType::Replace,
        };
        let entry = NavigationEntry {
            id,
            url: self.window.Document().url(),
            document: self.window.pipeline_id(),
            state,
        };
        navigation.update_entries(cx, kind, Some(entry), None);
    }

    /// Added for Sanderling: scrolls to where the page was when it left the current entry.
    pub(crate) fn restore_scroll_position(&self, cx: &mut JSContext) {
        let (state_id, url) = (self.state_id.get(), self.window.Document().url());
        let offset = (self.scrolled.borrow().iter())
            .find(|(id, other_url, ..)| *id == state_id && *other_url == url)
            .map(|(_, _, offset, _)| *offset);
        if let Some(offset) = offset {
            (self.window).scroll(cx, offset.x, offset.y, ScrollBehavior::Instant);
        } else if let Some(fragment) = url.fragment() {
            self.window.Document().scroll_to_the_fragment(cx, fragment);
        }
    }

    fn traverse_history(&self, direction: TraversalDirection) -> ErrorResult {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        if let Some(navigation) = self.window.existing_navigation() {
            navigation.note_traversal_by_script();
        }
        let _ = self
            .window
            .as_global_scope()
            .script_to_constellation_chan()
            .send(ScriptToConstellationMessage::TraverseHistory(
                SessionHistoryTraversalRequest::new(
                    self.window.webview_id(),
                    direction,
                    HistoryTraversalSource::Script,
                ),
            ));
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#history-traversal>
    /// Steps 5-16
    pub(crate) fn activate_state(
        &self,
        cx: &mut JSContext,
        state_id: Option<HistoryStateId>,
        url: ServoUrl,
        entry_id: Option<NavigationEntryId>,
    ) {
        // Steps 5
        let document = self.window.Document();
        let old_url = document.url();
        self.remember_scroll_position();
        document.set_url(url.clone());
        let left = (self.scrolled.borrow().iter())
            .find(|(id, other_url, ..)| *id == state_id && *other_url == url)
            .map(|(_, _, offset, restoration)| (*offset, *restoration));
        if let Some((_, restoration)) = left {
            self.scroll_restoration.set(restoration);
        }

        // Step 6
        let hash_changed = old_url.fragment() != url.fragment();

        let navigation = self.window.existing_navigation();
        let page_scrolls =
            (navigation.as_ref()).is_some_and(|navigation| navigation.takes_scroll_position());

        // Step 8
        // Changed for Sanderling: only for an entry whose position is unknown.
        if left.is_none() && !page_scrolls && let Some(fragment) = url.fragment() {
            document.scroll_to_the_fragment(cx, fragment);
        }

        // Step 11
        let state_changed = state_id != self.state_id.get();
        self.state_id.set(state_id);
        let serialized_data = match state_id {
            Some(state_id) => {
                let (tx, rx) =
                    generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
                let _ = self
                    .window
                    .as_global_scope()
                    .resource_threads()
                    .send(CoreResourceMsg::GetHistoryState(state_id, tx));
                rx.recv().unwrap()
            },
            None => None,
        };

        match serialized_data {
            Some(data) => {
                let data = StructuredSerializedData {
                    serialized: data,
                    ..Default::default()
                };
                rooted!(&in(cx) let mut state = UndefinedValue());
                if structuredclone::read_for_event(
                    cx,
                    self.window.as_global_scope(),
                    data,
                    state.handle_mut(),
                )
                .is_none()
                {
                    warn!("Error reading structuredclone data");
                }
                self.state.set(state.get());
            },
            None => {
                self.state.set(NullValue());
            },
        }

        // Added for Sanderling: the page hears of its new entry first.
        if let Some(navigation) = &navigation {
            navigation.update_entries(
                cx,
                NavigationType::Traverse,
                None,
                entry_id.map(|id| id.key),
            );
        }

        // TODO: Queue events on DOM Manipulation task source if non-blocking flag is set.
        // Step 16.1
        // Changed for Sanderling: also between two entries without a state.
        if state_changed || hash_changed {
            PopStateEvent::dispatch_jsval(
                cx,
                self.window.upcast::<EventTarget>(),
                &self.window,
                self.state.as_handle_value(),
            );
        }

        // Added for Sanderling: <https://html.spec.whatwg.org/multipage/#restore-scroll-position-data>
        if let Some((offset, ScrollRestoration::Auto)) = left &&
            !page_scrolls &&
            self.scroll_restoration.get() == ScrollRestoration::Auto
        {
            (self.window).scroll(cx, offset.x, offset.y, ScrollBehavior::Instant);
        }

        // Step 16.3
        if hash_changed {
            let event = HashChangeEvent::new(
                cx,
                &self.window,
                atom!("hashchange"),
                false,
                false,
                old_url.into_string(),
                url.into_string(),
            );
            event
                .upcast::<Event>()
                .fire(cx, self.window.upcast::<EventTarget>());
        }
    }

    pub(crate) fn remove_states(&self, states: Vec<HistoryStateId>) {
        let _ = self
            .window
            .as_global_scope()
            .resource_threads()
            .send(CoreResourceMsg::RemoveHistoryStates(states));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-pushstate>
    /// <https://html.spec.whatwg.org/multipage/#dom-history-replacestate>
    fn push_or_replace_state(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        _title: DOMString,
        url: Option<USVString>,
        push_or_replace: PushOrReplace,
    ) -> ErrorResult {
        // Step 1
        let document = self.window.Document();

        // Step 2
        if !document.is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }

        // TODO: Step 3 Optionally abort these steps
        // https://github.com/servo/servo/issues/19159

        // Step 4. Let serializedData be StructuredSerializeForStorage(data). Rethrow any exceptions.
        let classic_state: ClassicState =
            Rc::new(RefCell::new(Some(structuredclone::write(cx, data, None)?)));

        // Step 5. Let newURL be document's URL.
        let new_url: ServoUrl = match url.filter(|url| !url.is_empty()) {
            // Step 6. If url is not null or the empty string, then:
            Some(urlstring) => {
                let document_url = document.url();

                // Step 6.1 Set newURL to the result of encoding-parsing a URL given url,
                // relative to the relevant settings object of history.
                let Ok(url) = ServoUrl::parse_with_base(Some(&document_url), &urlstring.0) else {
                    // Step 6.2 If newURL is failure, then throw a "SecurityError" DOMException.
                    return Err(Error::Security(Some("Invalid target URL".into())));
                };

                // Step 6.3 If document cannot have its URL rewritten to newURL,
                // then throw a "SecurityError" DOMException.
                if !Self::can_have_url_rewritten(&document_url, &url) {
                    return Err(Error::Security(Some(
                        "Document cannot have URL rewritten".into(),
                    )));
                }

                url
            },
            None => document.url(),
        };

        // Added for Sanderling: the page may want to do it by itself.
        if let Some(navigation) = self.window.existing_navigation() {
            let kind = match push_or_replace {
                PushOrReplace::Push => NavigationType::Push,
                PushOrReplace::Replace => NavigationType::Replace,
            };
            let outcome = navigation.fire_for_place(
                cx,
                kind,
                &new_url,
                true,
                NavigateSource::default(),
                None,
                Some(classic_state.clone()),
            );
            if outcome != Outcome::GoesOn {
                return Ok(());
            }
        }
        self.update_url_and_history(
            cx,
            new_url,
            Some(classic_state),
            push_or_replace,
            None,
        );
        Ok(())
    }

    /// Changed for Sanderling: a function of its own, for the Navigation API.
    /// <https://html.spec.whatwg.org/multipage/#url-and-history-update-steps>
    pub(crate) fn update_url_and_history(
        &self,
        cx: &mut JSContext,
        new_url: ServoUrl,
        classic_state: Option<ClassicState>,
        push_or_replace: PushOrReplace,
        navigation_state: NavigationState,
    ) {
        let document = self.window.Document();
        let entry_id = self.new_entry_id(push_or_replace);

        // Step 8
        let state_id = match push_or_replace {
            PushOrReplace::Push => {
                self.remember_scroll_position();
                let state_id = HistoryStateId::new();
                self.state_id.set(Some(state_id));
                let msg = ScriptToConstellationMessage::PushHistoryState(
                    state_id,
                    new_url.clone(),
                    entry_id,
                    navigation_state.clone(),
                );
                let _ = self
                    .window
                    .as_global_scope()
                    .script_to_constellation_chan()
                    .send(msg);
                state_id
            },
            PushOrReplace::Replace => {
                let state_id = match self.state_id.get() {
                    Some(state_id) => state_id,
                    None => {
                        let state_id = HistoryStateId::new();
                        self.state_id.set(Some(state_id));
                        state_id
                    },
                };
                let msg = ScriptToConstellationMessage::ReplaceHistoryState(
                    state_id,
                    new_url.clone(),
                    entry_id,
                    navigation_state.clone(),
                );
                let _ = self
                    .window
                    .as_global_scope()
                    .script_to_constellation_chan()
                    .send(msg);
                state_id
            },
        };

        let resource_threads = self.window.as_global_scope().resource_threads();
        let serialized_data = classic_state.and_then(|state| state.borrow_mut().take());
        let _ = resource_threads.send(match &serialized_data {
            Some(data) => CoreResourceMsg::SetHistoryState(state_id, data.serialized.clone()),
            None => CoreResourceMsg::RemoveHistoryStates(vec![state_id]),
        });

        // TODO: Step 9 Update current entry to represent a GET request
        // https://github.com/servo/servo/issues/19156

        // Step 10
        document.set_url(new_url);

        // Step 11
        rooted!(&in(cx) let mut state = NullValue());
        if let Some(data) = serialized_data {
            if structuredclone::read_for_event(cx, self.window.as_global_scope(), data, state.handle_mut())
                .is_none()
            {
                warn!("Error reading structuredclone data");
            }
        }

        // Step 12
        self.state.set(state.get());

        // TODO: Step 13 Update Document's latest entry to current entry
        // https://github.com/servo/servo/issues/19158

        self.tell_navigation(cx, push_or_replace, entry_id, navigation_state);
    }

    /// <https://html.spec.whatwg.org/multipage/#can-have-its-url-rewritten>
    /// Step 2-6
    pub(crate) fn can_have_url_rewritten(document_url: &ServoUrl, target_url: &ServoUrl) -> bool {
        // Step 2. If targetURL and documentURL differ in their scheme, username,
        // password, host, or port components, then return false.
        if target_url.scheme() != document_url.scheme() ||
            target_url.username() != document_url.username() ||
            target_url.password() != document_url.password() ||
            target_url.host() != document_url.host() ||
            target_url.port() != document_url.port()
        {
            return false;
        }

        // Step 3. If targetURL's scheme is an HTTP(S) scheme, then return true.
        // Sanderling: Chromium also lets an extension's pages and its own do this.
        if matches!(target_url.scheme(), "http" | "https") ||
            is_local_with_origin(target_url.scheme())
        {
            return true;
        }

        // Step 4. If targetURL's scheme is "file", then:
        if target_url.scheme() == "file" {
            // Step 4.1 If targetURL and documentURL differ in their path component, then return false.
            // Step 4.2 Return true.
            return target_url.path() == document_url.path();
        }

        // Step 5. If targetURL and documentURL differ in their path component
        // or query components, then return false.
        if target_url.path() != document_url.path() || target_url.query() != document_url.query() {
            return false;
        }

        // Step 6. Return true.
        true
    }
}

impl HistoryMethods<crate::DomTypeHolder> for History {
    /// <https://html.spec.whatwg.org/multipage/#dom-history-state>
    fn GetState(&self, _cx: &mut JSContext, mut retval: MutableHandleValue) -> Fallible<()> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        retval.set(self.state.get());
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-length>
    fn GetLength(&self) -> Fallible<u32> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }

        let Some((sender, recv)) =
            generic_channel::channel(self.global().time_profiler_chan().clone())
        else {
            return Err(Error::InvalidState(Some(
                "Failed to create channel to get session history length".into(),
            )));
        };

        let msg = ScriptToConstellationMessage::JointSessionHistoryLength(sender);

        self.window
            .as_global_scope()
            .script_to_constellation_chan()
            .send(msg)
            .map_err(|_| {
                Error::InvalidState(Some("Failed to send session history length request".into()))
            })?;

        recv.recv().map_err(|_| {
            Error::InvalidState(Some("Failed to receive session history length".into()))
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-scroll-restoration>
    fn GetScrollRestoration(&self) -> Fallible<ScrollRestoration> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        Ok(self.scroll_restoration.get())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-scroll-restoration>
    fn SetScrollRestoration(&self, value: ScrollRestoration) -> ErrorResult {
        let document = self.window.Document();
        if !document.is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        self.scroll_restoration.set(value);
        if value == ScrollRestoration::Manual {
            // Where the user has left this page earlier.
            document.set_scroll_to(None);
        }
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-go>
    fn Go(&self, cx: &mut JSContext, delta: i32) -> ErrorResult {
        let direction = match delta.cmp(&0) {
            Ordering::Greater => TraversalDirection::Forward(delta as usize),
            Ordering::Less => TraversalDirection::Back(-delta as usize),
            Ordering::Equal => return self.window.Location(cx).Reload(cx),
        };

        self.traverse_history(direction)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-back>
    fn Back(&self) -> ErrorResult {
        self.traverse_history(TraversalDirection::Back(1))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-forward>
    fn Forward(&self) -> ErrorResult {
        self.traverse_history(TraversalDirection::Forward(1))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-pushstate>
    fn PushState(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        title: DOMString,
        url: Option<USVString>,
    ) -> ErrorResult {
        self.push_or_replace_state(cx, data, title, url, PushOrReplace::Push)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-replacestate>
    fn ReplaceState(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        title: DOMString,
        url: Option<USVString>,
    ) -> ErrorResult {
        self.push_or_replace_state(cx, data, title, url, PushOrReplace::Replace)
    }
}
