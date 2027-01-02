/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::JSVal;
use js::rust::{HandleObject, HandleValue, MutableHandleValue};
use script_bindings::callback::{RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_base::id::HistoryStateId;
use servo_constellation_traits::StructuredSerializedData;
use servo_constellation_traits::navigation_entries::NavigationEntryId;
use servo_url::ServoUrl;
use stylo_atoms::Atom;

use crate::dom::abortcontroller::AbortController;
use crate::dom::abortsignal::AbortSignal;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigateEventInit, NavigateEventMethods, NavigationFocusReset, NavigationInterceptHandler,
    NavigationInterceptOptions, NavigationPrecommitHandler, NavigationScrollBehavior,
    NavigationType,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::focus::FocusableArea;
use crate::dom::element::Element;
use crate::dom::event::Event;
use crate::dom::formdata::FormData;
use crate::dom::navigationdestination::NavigationDestination;
use crate::dom::node::Node;
use crate::dom::node::focus::FocusTrigger;
use crate::dom::window::Window;

/// <https://html.spec.whatwg.org/multipage/#concept-navigateevent-interception-state>
#[derive(Clone, Copy, Debug, Default, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum InterceptionState {
    #[default]
    None,
    Intercepted,
    Committed,
    Scrolled,
    Finished,
}

/// The data of `history.state`, for the first who needs it. It can contain files and pictures.
pub(crate) type ClassicState = Rc<RefCell<Option<StructuredSerializedData>>>;

/// What makes the destination the current entry, once a page takes over the navigation.
#[derive(Clone, Debug, JSTraceable, MallocSizeOf)]
pub(crate) enum Commit {
    /// For a push, replace or reload, with the data of `history.state`.
    Place(
        #[no_trace]
        #[ignore_malloc_size_of = "Rc"]
        Option<ClassicState>,
    ),
    /// The user or a script goes back or forward within the page.
    Traverse {
        #[no_trace]
        state_id: Option<HistoryStateId>,
        #[no_trace]
        url: ServoUrl,
        #[no_trace]
        #[ignore_malloc_size_of = "small"]
        id: NavigationEntryId,
    },
}

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigateevent>
#[dom_struct]
pub(crate) struct NavigateEvent {
    event: Event,
    window: Dom<Window>,
    navigation_type: Cell<NavigationType>,
    destination: Dom<NavigationDestination>,
    can_intercept: bool,
    user_initiated: bool,
    hash_change: bool,
    signal: Dom<AbortSignal>,
    abort_controller: Option<Dom<AbortController>>,
    form_data: Option<Dom<FormData>>,
    download_request: Option<String>,
    #[ignore_malloc_size_of = "mozjs"]
    info: Heap<JSVal>,
    has_ua_visual_transition: bool,
    source_element: Option<Dom<Element>>,
    interception_state: Cell<InterceptionState>,
    handlers: DomRefCell<Vec<TracedCallback<NavigationInterceptHandler>>>,
    precommit_handlers: DomRefCell<Vec<TracedCallback<NavigationPrecommitHandler>>>,
    focus_reset: Cell<Option<NavigationFocusReset>>,
    scroll_behavior: Cell<Option<NavigationScrollBehavior>>,
    commit: DomRefCell<Option<Commit>>,
}

/// What a `NavigateEvent` tells the page.
pub(crate) struct NavigateEventDetails<'a> {
    pub navigation_type: NavigationType,
    pub destination: &'a NavigationDestination,
    pub can_intercept: bool,
    pub user_initiated: bool,
    pub hash_change: bool,
    pub form_data: Option<&'a FormData>,
    pub download_request: Option<String>,
    pub source_element: Option<&'a Element>,
}

impl NavigateEvent {
    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        (bubbles, cancelable): (bool, bool),
        details: NavigateEventDetails,
        signal: &AbortSignal,
        abort_controller: Option<&AbortController>,
        info: HandleValue,
        has_ua_visual_transition: bool,
    ) -> DomRoot<Self> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                window: Dom::from_ref(window),
                navigation_type: Cell::new(details.navigation_type),
                destination: Dom::from_ref(details.destination),
                can_intercept: details.can_intercept,
                user_initiated: details.user_initiated,
                hash_change: details.hash_change,
                signal: Dom::from_ref(signal),
                abort_controller: abort_controller.map(Dom::from_ref),
                form_data: details.form_data.map(Dom::from_ref),
                download_request: details.download_request,
                info: Heap::default(),
                has_ua_visual_transition,
                source_element: details.source_element.map(Dom::from_ref),
                interception_state: Default::default(),
                handlers: Default::default(),
                precommit_handlers: Default::default(),
                focus_reset: Default::default(),
                scroll_behavior: Default::default(),
                commit: Default::default(),
            }),
            window,
            proto,
        );
        event.info.set(info.get());
        event.upcast::<Event>().init_event(type_, bubbles, cancelable);
        event
    }

    /// The event of a real navigation.
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        cancelable: bool,
        details: NavigateEventDetails,
        info: HandleValue,
        commit: Commit,
    ) -> DomRoot<Self> {
        let controller = AbortController::new_with_proto(cx, window.as_global_scope(), None);
        let event = Self::new_with_proto(
            cx,
            window,
            None,
            atom!("navigate"),
            (false, cancelable),
            details,
            &controller.signal(),
            Some(&controller),
            info,
            false,
        );
        *event.commit.borrow_mut() = Some(commit);
        event
    }

    pub(crate) fn interception_state(&self) -> InterceptionState {
        self.interception_state.get()
    }

    pub(crate) fn set_interception_state(&self, state: InterceptionState) {
        self.interception_state.set(state);
    }

    pub(crate) fn abort_controller(&self) -> Option<DomRoot<AbortController>> {
        self.abort_controller.as_deref().map(DomRoot::from_ref)
    }

    pub(crate) fn is_aborted(&self) -> bool {
        self.signal.aborted()
    }

    pub(crate) fn take_commit(&self) -> Option<Commit> {
        self.commit.borrow_mut().take()
    }

    pub(crate) fn navigation_type(&self) -> NavigationType {
        self.navigation_type.get()
    }

    pub(crate) fn set_navigation_type(&self, navigation_type: NavigationType) {
        self.navigation_type.set(navigation_type);
    }

    pub(crate) fn destination(&self) -> &NavigationDestination {
        &self.destination
    }

    pub(crate) fn set_info(&self, info: HandleValue) {
        self.info.set(info.get());
    }

    pub(crate) fn add_handler(&self, handler: &RootedCallback<NavigationInterceptHandler>) {
        self.handlers.borrow_mut().push(handler.to_traced());
    }

    pub(crate) fn handlers(
        &self,
        cx: &JSContext,
    ) -> Vec<RootedCallback<NavigationInterceptHandler>> {
        self.handlers.borrow().iter().map(|handler| handler.root(cx)).collect()
    }

    pub(crate) fn precommit_handlers(
        &self,
        cx: &JSContext,
    ) -> Vec<RootedCallback<NavigationPrecommitHandler>> {
        self.precommit_handlers.borrow().iter().map(|handler| handler.root(cx)).collect()
    }

    /// <https://html.spec.whatwg.org/multipage/#navigateevent-perform-shared-checks>
    pub(crate) fn perform_shared_checks(&self) -> ErrorResult {
        if !self.window.Document().is_fully_active() {
            return Err(Error::InvalidState(Some(
                "The document is not active.".to_owned(),
            )));
        }
        if !self.event.IsTrusted() {
            return Err(Error::Security(Some(
                "This is not the event of a real navigation.".to_owned(),
            )));
        }
        if self.event.DefaultPrevented() {
            return Err(Error::InvalidState(Some(
                "The navigation has been canceled.".to_owned(),
            )));
        }
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#navigateevent-finish>
    pub(crate) fn finish(&self, cx: &mut JSContext, did_fulfill: bool, focus_changed: bool) {
        match self.interception_state.get() {
            InterceptionState::Committed | InterceptionState::Scrolled => {},
            InterceptionState::Intercepted => {
                self.interception_state.set(InterceptionState::Finished);
                return;
            },
            _ => return,
        }
        if !focus_changed && self.focus_reset.get() != Some(NavigationFocusReset::Manual) {
            self.reset_focus(cx);
        }
        if did_fulfill &&
            self.interception_state.get() == InterceptionState::Committed &&
            self.scroll_behavior.get() != Some(NavigationScrollBehavior::Manual)
        {
            self.process_scroll_behavior(cx);
        }
        self.interception_state.set(InterceptionState::Finished);
    }

    /// <https://html.spec.whatwg.org/multipage/#potentially-reset-the-focus>
    fn reset_focus(&self, cx: &mut JSContext) {
        let document = self.window.Document();
        let Some(root) = document.GetDocumentElement() else {
            return;
        };
        rooted!(&in(cx) let mut area =
            root.upcast::<Node>().autofocus_delegate(cx, FocusTrigger::Script));
        if area.is_none() {
            let body = document.GetBody().map(DomRoot::upcast::<Node>);
            let target = body.unwrap_or_else(|| DomRoot::upcast(root));
            area.set(target.get_the_focusable_area(cx, FocusTrigger::Script));
        }
        let area = area.take().unwrap_or(FocusableArea::Viewport);
        rooted!(&in(cx) let area = area);
        document.focus_handler().focus(cx, &area, FocusTrigger::Script);
    }

    /// <https://html.spec.whatwg.org/multipage/#process-scroll-behavior>
    fn process_scroll_behavior(&self, cx: &mut JSContext) {
        self.interception_state.set(InterceptionState::Scrolled);
        let history = self.window.History(cx);
        match self.navigation_type.get() {
            NavigationType::Traverse | NavigationType::Reload => history.restore_scroll_position(cx),
            NavigationType::Push | NavigationType::Replace => {
                let document = self.window.Document();
                let url = document.url();
                document.scroll_to_the_fragment(cx, url.fragment().unwrap_or_default());
            },
        }
    }
}

impl NavigateEventMethods<crate::DomTypeHolder> for NavigateEvent {
    /// <https://html.spec.whatwg.org/multipage/#navigateevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &NavigateEventInit,
    ) -> DomRoot<Self> {
        Self::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            (init.parent.bubbles, init.parent.cancelable),
            NavigateEventDetails {
                navigation_type: init.navigationType,
                destination: &init.destination,
                can_intercept: init.canIntercept,
                user_initiated: init.userInitiated,
                hash_change: init.hashChange,
                form_data: init.formData.as_deref(),
                download_request: init.downloadRequest.as_ref().map(|name| name.str().to_owned()),
                source_element: init.sourceElement.as_deref(),
            },
            &init.signal,
            None,
            init.info.as_handle_value(),
            init.hasUAVisualTransition,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-navigationtype>
    fn NavigationType(&self) -> NavigationType {
        self.navigation_type.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-destination>
    fn Destination(&self) -> DomRoot<NavigationDestination> {
        DomRoot::from_ref(&self.destination)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-canintercept>
    fn CanIntercept(&self) -> bool {
        self.can_intercept
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-userinitiated>
    fn UserInitiated(&self) -> bool {
        self.user_initiated
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-hashchange>
    fn HashChange(&self) -> bool {
        self.hash_change
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-signal>
    fn Signal(&self) -> DomRoot<AbortSignal> {
        DomRoot::from_ref(&self.signal)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-formdata>
    fn GetFormData(&self) -> Option<DomRoot<FormData>> {
        self.form_data.as_deref().map(DomRoot::from_ref)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-downloadrequest>
    fn GetDownloadRequest(&self) -> Option<DOMString> {
        self.download_request.clone().map(DOMString::from)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-info>
    fn Info(&self, mut retval: MutableHandleValue) {
        retval.set(self.info.get());
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-hasuavisualtransition>
    fn HasUAVisualTransition(&self) -> bool {
        self.has_ua_visual_transition
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-sourceelement>
    fn GetSourceElement(&self) -> Option<DomRoot<Element>> {
        self.source_element.as_deref().map(DomRoot::from_ref)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-intercept>
    fn Intercept(&self, cx: &mut JSContext, options: &NavigationInterceptOptions) -> ErrorResult {
        self.perform_shared_checks()?;
        if !self.can_intercept {
            return Err(Error::Security(Some(
                "A page cannot take over this navigation.".to_owned(),
            )));
        }
        if !self.event.dispatching() {
            return Err(Error::InvalidState(Some(
                "The event has been handled already.".to_owned(),
            )));
        }
        if let Some(handler) = &options.precommitHandler {
            if !self.event.Cancelable() {
                return Err(Error::InvalidState(Some(
                    "This navigation cannot wait, as it cannot be canceled.".to_owned(),
                )));
            }
            self.precommit_handlers.borrow_mut().push(handler.root(cx).to_traced());
        }
        self.interception_state.set(InterceptionState::Intercepted);
        if let Some(handler) = &options.handler {
            self.add_handler(&handler.root(cx));
        }
        if let Some(focus_reset) = options.focusReset {
            self.focus_reset.set(Some(focus_reset));
        }
        if let Some(scroll) = options.scroll {
            self.scroll_behavior.set(Some(scroll));
        }
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigateevent-scroll>
    fn Scroll(&self, cx: &mut JSContext) -> ErrorResult {
        self.perform_shared_checks()?;
        if self.interception_state.get() != InterceptionState::Committed {
            return Err(Error::InvalidState(Some(
                "The page can only be scrolled once, after the address has changed.".to_owned(),
            )));
        }
        self.process_scroll_behavior(cx);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
