/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::SourceBufferListBinding::SourceBufferListMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::window::Window;

/// <https://w3c.github.io/media-source/#sourcebufferlist>
#[dom_struct]
pub(crate) struct SourceBufferList {
    eventtarget: EventTarget,
    buffers: DomRefCell<Vec<Dom<SourceBuffer>>>,
}

impl SourceBufferList {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        let list = Self {
            eventtarget: EventTarget::new_inherited(),
            buffers: Default::default(),
        };
        reflect_dom_object(cx, Box::new(list), window)
    }

    pub(crate) fn contains(&self, buffer: &SourceBuffer) -> bool {
        self.buffers.borrow().iter().any(|own| &**own == buffer)
    }

    /// Whether something is being appended to one of them, or removed.
    pub(crate) fn any_updating(&self) -> bool {
        self.buffers.borrow().iter().any(|buffer| buffer.is_updating())
    }

    pub(crate) fn first(&self) -> Option<DomRoot<SourceBuffer>> {
        self.buffers.borrow().first().map(|buffer| buffer.as_rooted())
    }

    pub(crate) fn add(&self, buffer: &SourceBuffer) {
        self.buffers.borrow_mut().push(Dom::from_ref(buffer));
        self.queue_event(atom!("addsourcebuffer"));
    }

    pub(crate) fn remove(&self, buffer: &SourceBuffer) {
        if self.contains(buffer) {
            self.buffers.borrow_mut().retain(|own| &**own != buffer);
            self.queue_event(atom!("removesourcebuffer"));
        }
    }

    fn queue_event(&self, name: Atom) {
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue_simple_event(self.upcast(), name);
    }
}

impl SourceBufferListMethods<crate::DomTypeHolder> for SourceBufferList {
    /// <https://w3c.github.io/media-source/#dom-sourcebufferlist-length>
    fn Length(&self) -> u32 {
        self.buffers.borrow().len() as u32
    }

    /// <https://w3c.github.io/media-source/#dfn-sourcebufferlist-getter>
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<SourceBuffer>> {
        let buffers = self.buffers.borrow();
        buffers.get(index as usize).map(|buffer| buffer.as_rooted())
    }

    // <https://w3c.github.io/media-source/#dom-sourcebufferlist-onaddsourcebuffer>
    event_handler!(addsourcebuffer, GetOnaddsourcebuffer, SetOnaddsourcebuffer);

    // <https://w3c.github.io/media-source/#dom-sourcebufferlist-onremovesourcebuffer>
    event_handler!(removesourcebuffer, GetOnremovesourcebuffer, SetOnremovesourcebuffer);
}
