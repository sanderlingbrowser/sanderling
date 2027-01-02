/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationActivationMethods, NavigationType,
};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::window::Window;

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigationactivation>
#[dom_struct]
pub(crate) struct NavigationActivation {
    reflector_: Reflector,
    from: Option<Dom<NavigationHistoryEntry>>,
    entry: Dom<NavigationHistoryEntry>,
    navigation_type: NavigationType,
}

impl NavigationActivation {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        from: Option<&NavigationHistoryEntry>,
        entry: &NavigationHistoryEntry,
        navigation_type: NavigationType,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                from: from.map(Dom::from_ref),
                entry: Dom::from_ref(entry),
                navigation_type,
            }),
            window,
        )
    }
}

impl NavigationActivationMethods<crate::DomTypeHolder> for NavigationActivation {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigationactivation-from>
    fn GetFrom(&self) -> Option<DomRoot<NavigationHistoryEntry>> {
        self.from.as_deref().map(DomRoot::from_ref)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationactivation-entry>
    fn Entry(&self) -> DomRoot<NavigationHistoryEntry> {
        DomRoot::from_ref(&self.entry)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigationactivation-navigationtype>
    fn NavigationType(&self) -> NavigationType {
        self.navigation_type
    }
}
