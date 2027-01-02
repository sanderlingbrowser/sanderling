/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::codegen::Bindings::PictureInPictureWindowBinding::PictureInPictureWindowMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::eventtarget::EventTarget;
use crate::dom::window::Window;

/// Added for Sanderling: <https://w3c.github.io/picture-in-picture/#interface-picture-in-picture-window>
#[dom_struct]
pub(crate) struct PictureInPictureWindow {
    eventtarget: EventTarget,
    size: Cell<(u32, u32)>,
}

impl PictureInPictureWindow {
    pub(crate) fn new(cx: &mut JSContext, window: &Window, size: (u32, u32)) -> DomRoot<Self> {
        let small_window = Box::new(Self {
            eventtarget: EventTarget::new_inherited(),
            size: Cell::new(size),
        });
        reflect_dom_object(cx, small_window, window)
    }

    /// Returns whether it had another one.
    pub(crate) fn set_size(&self, size: (u32, u32)) -> bool {
        self.size.replace(size) != size
    }
}

impl PictureInPictureWindowMethods<crate::DomTypeHolder> for PictureInPictureWindow {
    /// <https://w3c.github.io/picture-in-picture/#dom-pictureinpicturewindow-width>
    fn Width(&self) -> i32 {
        self.size.get().0 as i32
    }

    /// <https://w3c.github.io/picture-in-picture/#dom-pictureinpicturewindow-height>
    fn Height(&self) -> i32 {
        self.size.get().1 as i32
    }

    // https://w3c.github.io/picture-in-picture/#dom-pictureinpicturewindow-onresize
    event_handler!(resize, GetOnresize, SetOnresize);
}
