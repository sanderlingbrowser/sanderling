/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */


use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::callback::RootedCallback;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationHistoryBehavior, NavigationInterceptHandler, NavigationNavigateOptions,
    NavigationPrecommitControllerMethods, NavigationType,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::str::USVString;
use crate::dom::bindings::structuredclone;
use crate::dom::history::History;
use crate::dom::navigateevent::{InterceptionState, NavigateEvent};
use crate::dom::window::Window;

/// Added for Sanderling:
/// <https://html.spec.whatwg.org/multipage/#navigationprecommitcontroller>
#[dom_struct]
pub(crate) struct NavigationPrecommitController {
    reflector_: Reflector,
    window: Dom<Window>,
    event: Dom<NavigateEvent>,
}

impl NavigationPrecommitController {
    pub(crate) fn new(cx: &mut JSContext, window: &Window, event: &NavigateEvent) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                window: Dom::from_ref(window),
                event: Dom::from_ref(event),
            }),
            window,
        )
    }

    fn check(&self) -> ErrorResult {
        self.event.perform_shared_checks()?;
        if self.event.interception_state() != InterceptionState::Intercepted {
            return Err(Error::InvalidState(Some(
                "The navigation has been committed already.".to_owned(),
            )));
        }
        Ok(())
    }
}

impl NavigationPrecommitControllerMethods<crate::DomTypeHolder> for NavigationPrecommitController {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigationprecommitcontroller-redirect>
    fn Redirect(
        &self,
        cx: &mut JSContext,
        url: USVString,
        options: &NavigationNavigateOptions,
    ) -> ErrorResult {
        self.check()?;
        let kind = self.event.navigation_type();
        if !matches!(kind, NavigationType::Push | NavigationType::Replace) {
            return Err(Error::InvalidState(Some(
                "Only a push or replace navigation can be redirected.".to_owned(),
            )));
        }
        let document = self.window.Document();
        let url = document
            .encoding_parse_a_url(&url.0)
            .map_err(|_| Error::Syntax(Some("The address is not valid.".to_owned())))?;
        if !History::can_have_url_rewritten(&document.url(), &url) {
            return Err(Error::Security(Some(
                "The page cannot have that address.".to_owned(),
            )));
        }
        match options.history {
            NavigationHistoryBehavior::Push => self.event.set_navigation_type(NavigationType::Push),
            NavigationHistoryBehavior::Replace => {
                self.event.set_navigation_type(NavigationType::Replace)
            },
            NavigationHistoryBehavior::Auto => {},
        }
        let destination = self.event.destination();
        if !options.state.get().is_undefined() {
            let state = structuredclone::write(cx, options.state.as_handle_value(), None)?;
            destination.set_state(Some(state.serialized.clone()));
            if let Some(navigation) = self.window.existing_navigation() {
                navigation.set_upcoming_state(Some(state.serialized));
            }
        }
        destination.set_url(url);
        if !options.parent.info.get().is_undefined() {
            self.event.set_info(options.parent.info.as_handle_value());
        }
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationprecommitcontroller-addhandler>
    fn AddHandler(&self, handler: RootedCallback<NavigationInterceptHandler>) -> ErrorResult {
        self.check()?;
        self.event.add_handler(&handler);
        Ok(())
    }
}
