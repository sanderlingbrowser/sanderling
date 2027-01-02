/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use atomic_refcell::{AtomicRef, AtomicRefCell};
use dom_struct::dom_struct;
use indexmap::IndexSet;
use js::context::{JSContext, NoGC};
use script_bindings::codegen::GenericBindings::ElementInternalsBinding::CustomStateSetMethods;
use script_bindings::like::Setlike;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use style::selector_parser::Snapshot;
use style::values::AtomIdent;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::window::Window;

/// <https://html.spec.whatwg.org/multipage/#customstateset>
#[dom_struct]
pub(crate) struct CustomStateSet {
    reflector: Reflector,
    #[no_trace]
    internal: AtomicRefCell<IndexSet<DOMString>>,
    owner_element: Dom<HTMLElement>,
}

impl CustomStateSet {
    fn new_inherited(element: &HTMLElement) -> Self {
        Self {
            reflector: Reflector::new(),
            internal: Default::default(),
            owner_element: Dom::from_ref(element),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window, element: &HTMLElement) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::new_inherited(element)), window)
    }

    pub(crate) fn set_for_layout(&self) -> AtomicRef<'_, IndexSet<DOMString>> {
        self.internal.borrow()
    }

    /// Sanderling: only notes the states as they were, as with attributes. Which elements have to
    /// match selectors again follows from that, and what has to be laid out from their new styles.
    fn states_will_change(&self, no_gc: &NoGC) {
        let element = self.owner_element.upcast::<Element>();
        let document = element.owner_document_unrooted(no_gc);
        if !element.is_connected() || !document.has_browsing_context() {
            return;
        }
        let mut restyle = document.ensure_pending_restyle(element);
        restyle
            .snapshot
            .get_or_insert_with(Snapshot::new)
            .custom_states
            .get_or_insert_with(|| {
                self.internal
                    .borrow()
                    .iter()
                    .map(|state| AtomIdent::from(&*state.str()))
                    .collect()
            });
    }
}

impl Setlike for CustomStateSet {
    type Key = DOMString;

    #[inline(always)]
    fn get_index(&self, cx: &mut JSContext, index: u32) -> Option<Self::Key> {
        self.internal.get_index(cx, index)
    }

    #[inline(always)]
    fn size(&self, cx: &mut JSContext) -> u32 {
        self.internal.size(cx)
    }

    #[inline(always)]
    fn add(&self, cx: &mut JSContext, key: Self::Key) {
        if !self.internal.borrow().contains(&key) {
            self.states_will_change(cx.no_gc());
            self.internal.add(cx, key);
        }
    }

    #[inline(always)]
    fn has(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        self.internal.has(cx, key)
    }

    #[inline(always)]
    fn clear(&self, cx: &mut JSContext) {
        if self.internal.size(cx) != 0 {
            self.states_will_change(cx.no_gc());
            self.internal.clear(cx);
        }
    }

    #[inline(always)]
    fn delete(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        if !self.internal.borrow().contains(&key) {
            return false;
        }
        self.states_will_change(cx.no_gc());
        // The order is what a script goes through, so the others keep their places.
        self.internal.borrow_mut().shift_remove(&key)
    }
}

impl CustomStateSetMethods<crate::DomTypeHolder> for CustomStateSet {
    /// <https://html.spec.whatwg.org/multipage/#customstateset>
    fn Size(&self) -> u32 {
        self.internal.borrow().len() as u32
    }
}
