/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::codegen::Bindings::ScreenBinding::ScreenMethods;
use crate::dom::bindings::codegen::Bindings::ScreenOrientationBinding::{
    OrientationLockType, OrientationType, ScreenOrientationMethods,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::screen::Screen;
use crate::dom::window::Window;

/// <https://w3c.github.io/screen-orientation/#screenorientation-interface>
#[dom_struct]
pub(crate) struct ScreenOrientation {
    eventtarget: EventTarget,
    screen: Dom<Screen>,
}

impl ScreenOrientation {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        screen: &Screen,
    ) -> DomRoot<ScreenOrientation> {
        let orientation = ScreenOrientation {
            eventtarget: EventTarget::new_inherited(),
            screen: Dom::from_ref(screen),
        };
        reflect_dom_object(cx, Box::new(orientation), window)
    }
}

impl ScreenOrientationMethods<crate::DomTypeHolder> for ScreenOrientation {
    /// <https://w3c.github.io/screen-orientation/#dom-screenorientation-lock>
    fn Lock(&self, cx: &mut JSContext, _: OrientationLockType) -> RootedPromise {
        // As on other desktop browsers.
        let promise = Promise::new(cx, &self.global());
        promise.reject_error(cx, Error::NotSupported(None));
        promise
    }

    /// <https://w3c.github.io/screen-orientation/#dom-screenorientation-unlock>
    fn Unlock(&self) {}

    /// <https://w3c.github.io/screen-orientation/#dom-screenorientation-type>
    fn Type(&self) -> OrientationType {
        if *self.screen.Height() > *self.screen.Width() {
            OrientationType::Portrait_primary
        } else {
            OrientationType::Landscape_primary
        }
    }

    /// <https://w3c.github.io/screen-orientation/#dom-screenorientation-angle>
    fn Angle(&self) -> u16 {
        // How the screen is turned from its natural position, which is how it stands.
        0
    }

    // https://w3c.github.io/screen-orientation/#dom-screenorientation-onchange
    event_handler!(change, GetOnchange, SetOnchange);
}
