/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use atomic_refcell::AtomicRefCell;
use dom_struct::dom_struct;
use indexmap::IndexSet;
use js::context::{JSContext, NoGC};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::ViewTransitionBinding::ViewTransitionTypeSetMethods;
use script_bindings::like::Setlike;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use style::Atom;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::{Node, NodeDamage};
use crate::dom::window::Window;

/// Added for Sanderling: <https://drafts.csswg.org/css-view-transitions-2/#viewtransitiontypeset>
#[dom_struct]
pub(crate) struct ViewTransitionTypeSet {
    reflector: Reflector,
    #[no_trace]
    names: AtomicRefCell<IndexSet<DOMString>>,
    /// The page whose root element matches `:active-view-transition-type()`.
    document: Dom<Document>,
}

impl ViewTransitionTypeSet {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        names: IndexSet<DOMString>,
    ) -> DomRoot<Self> {
        let set = Self {
            reflector: Reflector::new(),
            names: AtomicRefCell::new(names),
            document: Dom::from_ref(document),
        };
        reflect_dom_object(cx, Box::new(set), window)
    }

    pub(crate) fn to_atoms(&self) -> Vec<Atom> {
        self.names
            .borrow()
            .iter()
            .map(|name| Atom::from(&*name.str()))
            // Selectors can't name these.
            .filter(|name| {
                !name.eq_str_ignore_ascii_case("none") &&
                    !name.to_ascii_lowercase().starts_with("-ua-")
            })
            .collect()
    }

    /// The styles of a running transition may depend on these.
    fn changed(&self, no_gc: &NoGC) {
        let is_active = self
            .document
            .active_view_transition()
            .is_some_and(|transition| transition.has_types(self));
        if is_active && let Some(root) = self.document.GetDocumentElement() {
            self.tell(&root, no_gc);
        }
    }

    pub(crate) fn tell(&self, root: &Element, no_gc: &NoGC) {
        root.set_transition_types(no_gc, self.to_atoms());
        root.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }
}

impl Setlike for ViewTransitionTypeSet {
    type Key = DOMString;

    fn get_index(&self, cx: &mut JSContext, index: u32) -> Option<Self::Key> {
        self.names.get_index(cx, index)
    }

    fn size(&self, cx: &mut JSContext) -> u32 {
        self.names.size(cx)
    }

    fn add(&self, cx: &mut JSContext, key: Self::Key) {
        self.names.add(cx, key);
        self.changed(cx.no_gc());
    }

    fn has(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        self.names.has(cx, key)
    }

    fn clear(&self, cx: &mut JSContext) {
        self.names.clear(cx);
        self.changed(cx.no_gc());
    }

    fn delete(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        let was_there = self.names.delete(cx, key);
        if was_there {
            self.changed(cx.no_gc());
        }
        was_there
    }
}

impl ViewTransitionTypeSetMethods<crate::DomTypeHolder> for ViewTransitionTypeSet {
    fn Size(&self) -> u32 {
        self.names.borrow().len() as u32
    }
}
