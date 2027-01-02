/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://html.spec.whatwg.org/multipage/#the-directionality>.
//!
//! Elements that have a direction of their own keep it in their state, as `ElementState::LTR` or
//! `ElementState::RTL`: those with a valid `dir`, `<bdi>` and telephone fields. All others have the
//! direction of the closest one around them, which is only looked up when somebody asks.
//!
//! `dir=auto` and `<bdi>` take theirs from the text in them. They also have
//! `ElementState::HAS_DIR_ATTR_LIKE_AUTO`. A change of that text does not look for the direction
//! again, but only marks the element with `NodeFlags::DIRECTION_IS_STALE`, so that many changes
//! together cost one search before the next layout. Until then, and always outside of a document
//! with a window, a question about the direction searches the text itself.

use std::cell::Cell;

use html5ever::{local_name, ns};
use js::context::NoGC;
use layout_api::with_layout_state;
use rustc_hash::FxHashSet;
use script_bindings::cell::DomRefCell;
use stylo_dom::ElementState;
use unicode_bidi::{BidiClass, bidi_class};

use crate::dom::NodeFlags;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, LayoutDom, ToLayout};
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::htmlslotelement::HTMLSlotElement;
use crate::dom::html::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::text::Text;

/// What a document knows about elements that take their direction from the text in them.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Directions {
    /// Whether there ever was one. Without, changes of the document need not look for any.
    has_auto_elements: Cell<bool>,
    /// Those whose text has changed, in the document.
    stale: DomRefCell<FxHashSet<Dom<Element>>>,
    /// Those that have the direction of the host of their shadow tree, as a slot comes before any
    /// letter in them. Nothing in their own tree changes when the host gets another one.
    from_hosts: DomRefCell<FxHashSet<Dom<Element>>>,
}

impl Directions {
    pub(crate) fn has_auto_elements(&self) -> bool {
        self.has_auto_elements.get()
    }

    fn forget(&self, element: &Element) {
        for elements in [&self.stale, &self.from_hosts] {
            let mut elements = elements.borrow_mut();
            if !elements.is_empty() {
                elements.remove(&Dom::from_ref(element));
            }
        }
    }

    /// Some element has another direction than before, and it could be a host, or around one.
    fn note_direction_of_hosts_changed(&self, no_gc: &NoGC) {
        if self.from_hosts.borrow().is_empty() {
            return;
        }
        let elements: Vec<_> = self
            .from_hosts
            .borrow()
            .iter()
            .map(|element| DomRoot::from_ref(&**element))
            .collect();
        for element in elements {
            element.note_direction_is_stale(no_gc);
        }
    }
}

/// Whether the text is right-to-left as its first letter with a direction is, if it has one.
/// <https://html.spec.whatwg.org/multipage/#text-node-directionality>
pub(crate) fn is_text_right_to_left(text: &str) -> Option<bool> {
    text.chars().find_map(|character| {
        if character.is_ascii() {
            return character.is_ascii_alphabetic().then_some(false);
        }
        match bidi_class(character) {
            BidiClass::L => Some(false),
            BidiClass::AL | BidiClass::R => Some(true),
            _ => None,
        }
    })
}

/// Where the direction of an element comes from, unless it is that of its parent.
enum OwnDirection {
    /// `dir=ltr` and the like, or the value of a field.
    Known { is_right_to_left: bool },
    /// The text in the element.
    Auto,
}

impl Document {
    /// Finds the directions of the elements whose text has changed. Has to be called before the
    /// styles are brought up to date.
    #[expect(unsafe_code)]
    pub(crate) fn update_directions(&self, no_gc: &NoGC) {
        let directions = self.directions();
        // The second round is for those that depend on a host, and there are seldom more.
        while !directions.stale.borrow().is_empty() {
            let elements: Vec<_> = directions
                .stale
                .borrow_mut()
                .drain()
                .map(|element| DomRoot::from_ref(&*element))
                .collect();
            let mut has_changes = false;
            for element in elements {
                let node = element.upcast::<Node>();
                if !node.get_flag(NodeFlags::DIRECTION_IS_STALE) || !node.is_connected() {
                    continue;
                }
                let traced_element = Dom::from_ref(&*element);
                let found = with_layout_state(|| {
                    // SAFETY: nothing changes the document meanwhile.
                    let element: LayoutDom<'_, Element> = unsafe { traced_element.to_layout() };
                    element.find_auto_direction()
                });
                node.set_flag(NodeFlags::DIRECTION_IS_STALE, false);
                if found.is_from_host {
                    directions.from_hosts.borrow_mut().insert(traced_element);
                } else if !directions.from_hosts.borrow().is_empty() {
                    directions.from_hosts.borrow_mut().remove(&traced_element);
                }
                if found.is_right_to_left != element.state().contains(ElementState::RTL) {
                    element.set_state(no_gc, ElementState::LTR, !found.is_right_to_left);
                    element.set_state(no_gc, ElementState::RTL, found.is_right_to_left);
                    element.restyle_with_descendants(no_gc);
                    has_changes = true;
                }
            }
            if has_changes {
                directions.note_direction_of_hosts_changed(no_gc);
            }
        }
    }
}

impl Element {
    /// <https://html.spec.whatwg.org/multipage/#the-directionality>
    #[expect(unsafe_code)]
    pub(crate) fn directionality(&self) -> &'static str {
        let traced_self = Dom::from_ref(self);
        let is_right_to_left = with_layout_state(|| {
            // SAFETY: nothing changes the document meanwhile.
            let element: LayoutDom<'_, Element> = unsafe { traced_self.to_layout() };
            element.is_right_to_left_for_layout()
        });
        if is_right_to_left { "rtl" } else { "ltr" }
    }

    fn has_auto_direction(&self) -> bool {
        self.state().contains(ElementState::HAS_DIR_ATTR_LIKE_AUTO)
    }

    fn own_direction(&self) -> Option<OwnDirection> {
        if !self.is_html_element() {
            return None;
        }
        let known = |is_right_to_left| Some(OwnDirection::Known { is_right_to_left });
        let input = self.downcast::<HTMLInputElement>();
        match self.get_attribute_string_value(&local_name!("dir")) {
            Some(value) if value.eq_ignore_ascii_case("ltr") => known(false),
            Some(value) if value.eq_ignore_ascii_case("rtl") => known(true),
            Some(value) if value.eq_ignore_ascii_case("auto") => {
                if let Some(input) = input {
                    known(input.is_value_right_to_left())
                } else if let Some(area) = self.downcast::<HTMLTextAreaElement>() {
                    known(area.is_value_right_to_left())
                } else {
                    Some(OwnDirection::Auto)
                }
            },
            _ if *self.local_name() == local_name!("bdi") => Some(OwnDirection::Auto),
            _ if input.is_some_and(HTMLInputElement::is_telephone_field) => known(false),
            _ => None,
        }
    }

    /// Has to be called when the `dir` attribute has changed, or the type or the value of a field.
    pub(crate) fn update_own_direction(&self, no_gc: &NoGC) {
        let old_state = self.state();
        let had_auto_direction = self.has_auto_direction();
        let own_direction = self.own_direction();
        let has_auto_direction = matches!(own_direction, Some(OwnDirection::Auto));
        let is_right_to_left = match own_direction {
            Some(OwnDirection::Known { is_right_to_left }) => Some(is_right_to_left),
            // The old one stays until somebody asks.
            Some(OwnDirection::Auto) => Some(old_state.contains(ElementState::RTL)),
            None => None,
        };
        self.set_state(no_gc, ElementState::LTR, is_right_to_left == Some(false));
        self.set_state(no_gc, ElementState::RTL, is_right_to_left == Some(true));
        self.set_state(
            no_gc,
            ElementState::HAS_DIR_ATTR_LIKE_AUTO,
            has_auto_direction,
        );

        let document = self.owner_document_unrooted(no_gc);
        if has_auto_direction && !had_auto_direction {
            self.note_direction_is_stale(no_gc);
        } else if had_auto_direction && !has_auto_direction {
            self.upcast::<Node>()
                .set_flag(NodeFlags::DIRECTION_IS_STALE, false);
            document.directions().forget(self);
        }

        let changes = (old_state ^ self.state()) & ElementState::DIR_STATES;
        if changes.is_empty() {
            return;
        }
        // Everything in here can have the direction of this element.
        self.restyle_with_descendants(no_gc);
        document.directions().note_direction_of_hosts_changed(no_gc);

        // An element with a direction of its own does not count for those around it.
        if document.directions().has_auto_elements() &&
            old_state.intersects(ElementState::DIR_STATES) != is_right_to_left.is_some()
        {
            let node = self.upcast::<Node>();
            node.note_slot_text_changed_for_direction(no_gc);
            if let Some(parent) = node.get_parent_node_unrooted(no_gc) {
                parent.note_text_changed_for_directions(no_gc);
            }
        }
    }

    /// The text of the element may give it another direction, if it takes it from there.
    pub(crate) fn note_direction_is_stale(&self, no_gc: &NoGC) {
        if self.has_auto_direction() &&
            !self
                .upcast::<Node>()
                .get_flag(NodeFlags::DIRECTION_IS_STALE)
        {
            self.mark_direction_as_stale(no_gc);
        }
    }

    fn mark_direction_as_stale(&self, no_gc: &NoGC) {
        let node = self.upcast::<Node>();
        node.set_flag(NodeFlags::DIRECTION_IS_STALE, true);
        if !node.is_connected() {
            return;
        }
        // Nobody would ever empty the list of a document that is not shown.
        let document = self.owner_document_unrooted(no_gc);
        if document.has_browsing_context() {
            let directions = document.directions();
            directions.has_auto_elements.set(true);
            directions.stale.borrow_mut().insert(Dom::from_ref(self));
        }
    }

    pub(crate) fn bind_direction_to_tree(&self, no_gc: &NoGC) {
        if self.has_auto_direction() {
            self.mark_direction_as_stale(no_gc);
        }
    }

    pub(crate) fn unbind_direction_from_tree(&self, no_gc: &NoGC) {
        if self.has_auto_direction() {
            self.upcast::<Node>()
                .set_flag(NodeFlags::DIRECTION_IS_STALE, true);
            self.owner_document_unrooted(no_gc)
                .directions()
                .forget(self);
        }
    }
}

impl Node {
    /// Some text in this node has changed, or has come or gone. Looks for the element that takes
    /// its direction from there, and for the slots that do. This is only needed in a document that
    /// [has such elements](Directions::has_auto_elements).
    pub(crate) fn note_text_changed_for_directions(&self, no_gc: &NoGC) {
        let mut current = self.downcast::<Element>().map(DomRoot::from_ref);
        while let Some(element) = current {
            element.note_direction_is_stale(no_gc);
            if ignores_text(&element) {
                return;
            }
            let node = element.upcast::<Node>();
            node.note_slot_text_changed_for_direction(no_gc);
            current = node.GetParentNode().and_then(DomRoot::downcast::<Element>);
        }
    }

    /// The same for the slot that this node itself is assigned to.
    pub(crate) fn note_slot_text_changed_for_direction(&self, no_gc: &NoGC) {
        if let Some(slot) = self.assigned_slot_unrooted(no_gc) {
            slot.upcast::<Element>().note_direction_is_stale(no_gc);
        }
    }
}

/// Whether elements around this one do not take their direction from the text in it.
/// <https://html.spec.whatwg.org/multipage/#contained-text-auto-directionality>
fn ignores_text(element: &Element) -> bool {
    // This includes `<bdi>`.
    element.state().intersects(ElementState::DIR_STATES) ||
        (matches!(
            *element.local_name(),
            local_name!("script") | local_name!("style") | local_name!("textarea")
        ) && *element.namespace() == ns!(html))
}

struct FoundDirection {
    is_right_to_left: bool,
    is_from_host: bool,
}

impl<'dom> LayoutDom<'dom, Element> {
    /// <https://html.spec.whatwg.org/multipage/#the-directionality>
    #[expect(unsafe_code)]
    pub(crate) fn is_right_to_left_for_layout(self) -> bool {
        let mut element = self;
        loop {
            let state = element.get_state_for_layout();
            if state.intersects(ElementState::DIR_STATES) {
                if unsafe {
                    element
                        .upcast::<Node>()
                        .get_flag(NodeFlags::DIRECTION_IS_STALE)
                } {
                    return element.find_auto_direction().is_right_to_left;
                }
                return state.contains(ElementState::RTL);
            }
            // <https://html.spec.whatwg.org/multipage/#parent-directionality>
            let Some(parent) = element.upcast::<Node>().parent_node_ref() else {
                return false;
            };
            element = if let Some(parent) = parent.downcast::<Element>() {
                parent
            } else if let Some(shadow_root) = parent.downcast::<ShadowRoot>() {
                shadow_root.get_host_for_layout()
            } else {
                return false;
            };
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#auto-directionality>, but for fields, whose
    /// direction is always known.
    #[expect(unsafe_code)]
    fn find_auto_direction(self) -> FoundDirection {
        let node = self.upcast::<Node>();
        let mut found = None;
        let slot = self
            .downcast::<HTMLSlotElement>()
            .filter(|slot| slot.unsafe_get().has_assigned_nodes());
        if let Some(slot) = slot &&
            node.containing_shadow_root_for_layout().is_some()
        {
            for slottable in slot.unsafe_get().assigned_nodes().iter() {
                let slottable: LayoutDom<'_, Node> = unsafe { slottable.0.to_layout() };
                found = match slottable.downcast::<Element>() {
                    Some(element) if ignores_text(element.unsafe_get()) => None,
                    Some(_) => slottable.find_direction_of_contained_text(),
                    None => slottable.find_direction_of_text(),
                };
                if found.is_some() {
                    break;
                }
            }
        } else {
            found = node.find_direction_of_contained_text();
        }
        found.unwrap_or(FoundDirection {
            is_right_to_left: false,
            is_from_host: false,
        })
    }
}

impl<'dom> LayoutDom<'dom, Node> {
    fn find_direction_of_text(self) -> Option<FoundDirection> {
        if !self.is::<Text>() {
            return None;
        }
        let is_right_to_left =
            is_text_right_to_left(&self.downcast::<CharacterData>()?.data_for_layout())?;
        Some(FoundDirection {
            is_right_to_left,
            is_from_host: false,
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#contained-text-auto-directionality>
    fn find_direction_of_contained_text(self) -> Option<FoundDirection> {
        let mut next = self.first_child_ref();
        while let Some(node) = next {
            let mut first_child = None;
            if let Some(element) = node.downcast::<Element>() {
                if !ignores_text(element.unsafe_get()) {
                    if element.is::<HTMLSlotElement>() &&
                        let Some(shadow_root) = node.containing_shadow_root_for_layout()
                    {
                        let host = shadow_root.get_host_for_layout();
                        return Some(FoundDirection {
                            is_right_to_left: host.is_right_to_left_for_layout(),
                            is_from_host: true,
                        });
                    }
                    first_child = node.first_child_ref();
                }
            } else if let Some(found) = node.find_direction_of_text() {
                return Some(found);
            }
            next = first_child.or_else(|| {
                let mut node = node;
                loop {
                    if node == self {
                        return None;
                    }
                    if let Some(sibling) = node.next_sibling_ref() {
                        return Some(sibling);
                    }
                    node = node.parent_node_ref()?;
                }
            });
        }
        None
    }
}
