/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::BarPropBinding::BarPropMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::window::Window;

/// A part of the browser's window, such as the toolbar.
/// <https://html.spec.whatwg.org/multipage/#barprop>
#[dom_struct]
pub(crate) struct BarProp {
    reflector_: Reflector,
    window: Dom<Window>,
}

impl BarProp {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<BarProp> {
        let bar = BarProp {
            reflector_: Reflector::new(),
            window: Dom::from_ref(window),
        };
        reflect_dom_object(cx, Box::new(bar), window)
    }
}

impl BarPropMethods<crate::DomTypeHolder> for BarProp {
    /// <https://html.spec.whatwg.org/multipage/#dom-barprop-visible>
    fn Visible(&self) -> bool {
        // The standard wants the same answer for all bars: whether the page is not in a popup.
        // Here every page opens in a tab of the normal window.
        !self.window.Closed()
    }
}
