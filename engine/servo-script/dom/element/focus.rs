/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use js::context::{JSContext, NoGC};
use script_bindings::codegen::GenericBindings::ElementBinding::ElementMethods;
use script_bindings::codegen::GenericBindings::ShadowRootBinding::ShadowRootMethods;
use script_bindings::codegen::InheritTypes::{ElementTypeId, HTMLElementTypeId, MathMLElementTypeId, NodeTypeId};
use script_bindings::inheritance::Castable;
use script_bindings::root::DomRoot;
use style::computed_values::visibility::T as Visibility;
use style::values::computed::Overflow;
use script_bindings::str::DOMString;
use xml5ever::local_name;

use crate::dom::Node;
use crate::dom::bindings::root::UnrootedDom;
use crate::dom::document::control_keys::is_radio_group_stop;
use crate::dom::document::focus::FocusableAreaKind;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::input_type::InputType;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::NodeTraits;
use crate::dom::types::{Element, HTMLAreaElement, HTMLCanvasElement, HTMLElement, HTMLImageElement};

impl Element {
    /// Sanderling: whether an image with the map of this `<area>` is on the page.
    fn has_map_on_page(&self, cx: &mut JSContext) -> bool {
        self.image_of_map()
            .is_some_and(|image| image.upcast::<Element>().has_css_layout_box_deprecated(cx))
    }

    /// Sanderling: the image that has this `<area>`.
    pub(crate) fn image_of_map(&self) -> Option<DomRoot<HTMLImageElement>> {
        self.owner_document()
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .filter_map(DomRoot::downcast::<HTMLImageElement>)
            .find(|image| {
                image.areas().is_some_and(|areas| {
                    areas.iter().any(|area| area.upcast::<Element>() == self)
                })
            })
    }

    /// <https://html.spec.whatwg.org/multipage/#focusable-area>
    ///
    /// The list of focusable areas at this point in the specification is both incomplete and leaves
    /// a lot up to the user agent. In addition, the specifications for "click focusable" and
    /// "sequentially focusable" are written in a way that they are subsets of all focusable areas.
    /// In order to avoid having to first determine whether an element is a focusable area and then
    /// work backwards to figure out what kind it is, this function attempts to classify the
    /// different types of focusable areas ahead of time so that the logic is useful for answering
    /// both "Is this element a focusable area?" and "Is this element click (or sequentially)
    /// focusable."
    pub(crate) fn focusable_area_kind(&self, cx: &mut JSContext) -> FocusableAreaKind {
        // Do not allow unrendered, disconnected, disabled or inert nodes to be focusable areas ever.
        let node: &Node = self.upcast();
        // Changed for Sanderling: an area of an image map has no box of its own. It is there if its
        // image is.
        let is_area = self.is::<HTMLAreaElement>();
        if !node.is_connected() ||
            !(self.has_css_layout_box_deprecated(cx) || (is_area && self.has_map_on_page(cx))) ||
            self.is_actually_disabled() ||
            node.is_inert(cx)
        {
            return Default::default();
        }

        // <https://www.w3.org/TR/css-display-4/#visibility>
        // Invisible elements are removed from navigation.
        // Sanderling: and those with `display: contents`, such as slots, have no box.
        if self.style(cx).is_some_and(|style| {
            style.get_inherited_box().visibility != Visibility::Visible ||
                (style.get_box().display.is_contents() &&
                    // Nothing in a canvas has a box.
                    !self
                        .upcast::<Node>()
                        .ancestors()
                        .any(|ancestor| ancestor.is::<HTMLCanvasElement>()))
        }) {
            return Default::default();
        }

        // An element with a shadow root that delegates focus should never itself be a focusable area.
        if self
            .shadow_root()
            .is_some_and(|shadow_root| shadow_root.DelegatesFocus())
        {
            return Default::default();
        }

        // > Elements that meet all the following criteria:
        // > the element's tabindex value is non-null, or the element is determined by the user agent to be focusable;
        // > the element is either not a shadow host, or has a shadow root whose delegates focus is false;
        // Note: Checked above
        // > the element is not actually disabled;
        // Note: Checked above
        // > the element is not inert;
        // Note: Checked above
        // > the element is either being rendered, delegating its rendering to its children, or
        // > being used as relevant canvas fallback content.
        // Note: Checked above
        // TODO: Handle fallback canvas content.
        match self.explicitly_set_tab_index() {
            // From <https://html.spec.whatwg.org/multipage/#tabindex-ordered-focus-navigation-scope>:
            // > A tabindex-ordered focus navigation scope is a list of focusable areas and focus
            // > navigation scope owners. Every focus navigation scope owner owner has tabindex-ordered
            // > focus navigation scope, whose contents are determined as follows:
            // >  - It contains all elements in owner's focus navigation scope that are themselves focus
            // >    navigation scope owners, except the elements whose tabindex value is a negative integer.
            // >  - It contains all of the focusable areas whose DOM anchor is an element in owner's focus
            // >    navigation scope, except the focusable areas whose tabindex value is a negative integer.
            Some(tab_index) if tab_index < 0 => return FocusableAreaKind::Click,
            Some(_) => return FocusableAreaKind::Click | FocusableAreaKind::Sequential,
            None => {},
        }

        // From <https://html.spec.whatwg.org/multipage/#tabindex-value>
        // > If the value is null
        // > ...
        // > Modulo platform conventions, it is suggested that the following elements should be
        // > considered as focusable areas and be sequentially focusable:
        let type_id = node.type_id();
        let is_focusable_area_due_to_type = match type_id {
            // >  - a elements that have an href attribute
            NodeTypeId::Element(ElementTypeId::HTMLElement(
                HTMLElementTypeId::HTMLAnchorElement,
            )) => self.has_attribute(&local_name!("href")),

            // Added for Sanderling, as in other browsers.
            NodeTypeId::Element(ElementTypeId::HTMLElement(
                HTMLElementTypeId::HTMLAreaElement,
            )) => self.has_attribute(&local_name!("href")),
            NodeTypeId::Element(ElementTypeId::MathMLElement(
                MathMLElementTypeId::MathMLAnchorElement,
            )) => self.has_attribute(&local_name!("href")),
            NodeTypeId::Element(ElementTypeId::SVGElement(..))
                if *self.local_name() == local_name!("a") =>
            {
                self.has_attribute(&local_name!("href")) ||
                    self.HasAttribute(DOMString::from("xlink:href"))
            },

            // >  - input elements whose type attribute are not in the Hidden state
            // >  - button elements
            // >  - select elements
            // >  - textarea elements
            // >  - Navigable containers
            //
            // Note: the `hidden` attribute is checked above for all elements.
            NodeTypeId::Element(ElementTypeId::HTMLElement(
                HTMLElementTypeId::HTMLInputElement |
                HTMLElementTypeId::HTMLButtonElement |
                HTMLElementTypeId::HTMLSelectElement |
                HTMLElementTypeId::HTMLTextAreaElement |
                HTMLElementTypeId::HTMLIFrameElement,
            )) => true,
            _ => {
                // >  - summary elements that are the first summary element child of a details element
                // >  - Editing hosts
                //
                // Changed for Sanderling: the standard adds elements with a `draggable` attribute if
                // they can be dragged without a mouse, which we don't offer. In the other browsers
                // they take no focus, neither at a click nor with Tab.
                self.downcast::<HTMLElement>().is_some_and(|html_element| {
                    html_element.is_a_summary_for_its_parent_details() ||
                        html_element.is_editing_host()
                })
            },
        };

        if is_focusable_area_due_to_type {
            return FocusableAreaKind::Click | FocusableAreaKind::Sequential;
        }

        // > The scrollable regions of elements that are being rendered and are not inert.
        //
        // Note that these kind of focusable areas are only focusable via the keyboard.
        if self
            .upcast::<Node>()
            .effective_overflow(cx)
            .is_some_and(|axes_overflow| {
                // This is checking whether there is an input event scrollable overflow value in
                // a given axis and also overflow in that same axis.
                (matches!(axes_overflow.x, Overflow::Auto | Overflow::Scroll) &&
                    self.ScrollWidth(cx) > self.ClientWidth(cx)) ||
                    (matches!(axes_overflow.y, Overflow::Auto | Overflow::Scroll) &&
                        self.ScrollHeight(cx) > self.ClientHeight(cx))
            }) &&
            // Changed for Sanderling: as in Chromium, an area with something to focus in it can be
            // scrolled from there, and is no stop of its own.
            !self.has_sequentially_focusable_descendant(cx)
        {
            return FocusableAreaKind::Sequential;
        }

        // > Any other element or part of an element determined by the user agent to be a focusable
        // > area, especially to aid with accessibility or to better match platform conventions.
        match type_id {
            NodeTypeId::Element(ElementTypeId::HTMLElement(
                HTMLElementTypeId::HTMLDialogElement,
            )) => FocusableAreaKind::Click,
            _ => Default::default(),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#sequentially-focusable>.
    pub(crate) fn is_sequentially_focusable(&self, cx: &mut JSContext) -> bool {
        // Changed for Sanderling: Tab stops once in a group of radio buttons.
        self.focusable_area_kind(cx)
            .contains(FocusableAreaKind::Sequential) &&
            self.downcast::<HTMLInputElement>().is_none_or(|input| {
                !matches!(*input.input_type(), InputType::Radio(_)) ||
                    is_radio_group_stop(cx, input)
            })
    }

    /// Sanderling: whether Tab stops at anything inside of this.
    fn has_sequentially_focusable_descendant(&self, cx: &mut JSContext) -> bool {
        self.upcast::<Node>()
            .traverse_preorder(ShadowIncluding::Yes)
            .skip(1)
            .filter_map(DomRoot::downcast::<Element>)
            .any(|element| {
                element
                    .focusable_area_kind(cx)
                    .contains(FocusableAreaKind::Sequential)
            })
    }

    /// Sanderling: whether the focus can be in the document of this `<iframe>`. As in Chromium, a
    /// frame that is not rendered never has it.
    pub(crate) fn frame_can_have_focus(&self, cx: &mut JSContext) -> bool {
        let node: &Node = self.upcast();
        node.is_connected() && self.has_css_layout_box_deprecated(cx) && !node.is_inert(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#focusable-area>
    pub(crate) fn is_focusable_area(&self, cx: &mut JSContext) -> bool {
        !self.focusable_area_kind(cx).is_empty()
    }

    pub(crate) fn set_focus_within_state_for_inclusive_ancestors(
        &self,
        no_gc: &NoGC,
        maybe_common_ancestor: Option<&Node>,
        focus_within_state: bool,
    ) {
        for ancestor in self
            .upcast::<Node>()
            .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
            .take_while(|ancestor| {
                maybe_common_ancestor.is_none_or(|common_ancestor| **ancestor != common_ancestor)
            })
        {
            if let Some(ancestor_element) = UnrootedDom::downcast::<Element>(ancestor) {
                ancestor_element.set_focus_within_state(no_gc, focus_within_state);
            }
        }
    }

    pub(crate) fn maybe_reset_focus_within_state(
        &self,
        no_gc: &NoGC,
        parent_element: Option<&Element>,
    ) {
        if !self.focus_within_state() {
            return;
        }
        if let Some(parent_element) = parent_element {
            parent_element.set_focus_within_state_for_inclusive_ancestors(no_gc, None, false);
        }
        self.set_focus_within_state(no_gc, false);
    }
}
