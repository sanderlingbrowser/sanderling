/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use net_traits::ResourceFetchTiming;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_base::cross_process_instant::CrossProcessInstant;

use crate::dom::bindings::codegen::Bindings::PerformanceTimingBinding::PerformanceTimingMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::document::document::NavigationTiming;
use crate::dom::performance::performance::since_unix_epoch;
use crate::dom::globalscope::GlobalScope;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct PerformanceTiming {
    reflector_: Reflector,
}

impl PerformanceTiming {
    pub(crate) fn new_inherited() -> PerformanceTiming {
        PerformanceTiming {
            reflector_: Reflector::new(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<PerformanceTiming> {
        reflect_dom_object(cx, Box::new(PerformanceTiming::new_inherited()), global)
    }

    fn instant_to_millis(instant: Option<CrossProcessInstant>) -> u64 {
        // From <https://www.w3.org/TR/navigation-timing/#terminology>:
        // Throughout this work, time is measured in milliseconds since midnight of January 1, 1970 (UTC).
        // What has not happened is zero.
        instant.map_or(0, |instant| {
            since_unix_epoch(instant).whole_milliseconds() as u64
        })
    }

    /// Sanderling: these times come from the request for the page.
    fn fetch_time(
        &self,
        time: impl Fn(&ResourceFetchTiming) -> Option<CrossProcessInstant>,
    ) -> u64 {
        let global = self.global();
        let document = global.downcast::<Window>().map(Window::Document);
        Self::instant_to_millis(
            document.and_then(|document| document.resource_fetch_timing().as_ref().and_then(time)),
        )
    }

    fn navigation_timing(&self) -> Option<Rc<NavigationTiming>> {
        self.global()
            .downcast::<Window>()
            .map(|window| window.Document().navigation_timing())
    }
}

impl PerformanceTimingMethods<crate::DomTypeHolder> for PerformanceTiming {
    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-navigationstart>
    fn NavigationStart(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.navigation_start.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-unloadeventstart
    fn UnloadEventStart(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.unload_event_start.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-unloadeventend>
    fn UnloadEventEnd(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.unload_event_end.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-redirectstart>
    fn RedirectStart(&self) -> u64 {
        self.fetch_time(|timing| timing.redirect_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-redirectend>
    fn RedirectEnd(&self) -> u64 {
        self.fetch_time(|timing| timing.redirect_end)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-fetchstart>
    fn FetchStart(&self) -> u64 {
        self.fetch_time(|timing| timing.fetch_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domainlookupstart>
    fn DomainLookupStart(&self) -> u64 {
        self.fetch_time(|timing| timing.domain_lookup_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domainlookupend>
    fn DomainLookupEnd(&self) -> u64 {
        self.fetch_time(|timing| timing.connect_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-connectstart>
    fn ConnectStart(&self) -> u64 {
        self.fetch_time(|timing| timing.connect_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-connectend>
    fn ConnectEnd(&self) -> u64 {
        self.fetch_time(|timing| timing.connect_end)
    }

    /// <https://w3c.github.io/navigation-timing#dom-performancetiming-secureconnectionstart>
    fn SecureConnectionStart(&self) -> u64 {
        self.fetch_time(|timing| timing.secure_connection_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-requeststart>
    fn RequestStart(&self) -> u64 {
        self.fetch_time(|timing| timing.request_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-responsestart>
    fn ResponseStart(&self) -> u64 {
        self.fetch_time(|timing| timing.response_start)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-responseend>
    fn ResponseEnd(&self) -> u64 {
        self.fetch_time(|timing| timing.response_end)
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domloading>
    fn DomLoading(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.dom_loading.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-dominteractive>
    fn DomInteractive(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.dom_interactive.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domcontentloadedeventstart>
    fn DomContentLoadedEventStart(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.dom_content_loaded_event_start.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domcontentloadedeventend>
    fn DomContentLoadedEventEnd(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.dom_content_loaded_event_end.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-domcomplete>
    fn DomComplete(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.dom_complete.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-loadeventstart>
    fn LoadEventStart(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.load_event_start.get()),
        )
    }

    /// <https://w3c.github.io/navigation-timing/#dom-performancetiming-loadeventend>
    fn LoadEventEnd(&self) -> u64 {
        Self::instant_to_millis(
            self.navigation_timing()
                .and_then(|timing| timing.load_event_end.get()),
        )
    }
}
