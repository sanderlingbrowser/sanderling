/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what a screen reader or a program for speaking does on a page. It is the
//! user who asks for it, so the page sees the same events as after a key or a click.

use accesskit::{Action, ActionData};
use js::context::JSContext;
use keyboard_types::{Key, KeyboardEvent, Modifiers, NamedKey};
use layout_api::AccessibilityActionRequest;
use script_bindings::codegen::GenericBindings::ElementBinding::ScrollLogicalPosition;
use script_bindings::codegen::GenericBindings::HTMLElementBinding::HTMLElementMethods;
use script_bindings::codegen::GenericBindings::HTMLInputElementBinding::HTMLInputElementMethods;
use script_bindings::codegen::GenericBindings::HTMLTextAreaElementBinding::HTMLTextAreaElementMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::{ScrollBehavior, WindowMethods};
use script_bindings::inheritance::Castable;
use script_bindings::str::DOMString;
use stylo_atoms::atom;

use crate::dom::document::document_event_handler::DocumentEventHandler;
use crate::dom::document::focus::FocusableAreaKind;
use crate::dom::element::Element;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::htmlselectelement::HTMLSelectElement;
use crate::dom::html::form_controls::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::html::form_controls::input_type::InputType;
use crate::dom::html::form_controls::text_control::TextControlElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::Node;
use crate::dom::useractivation::UserActivation;
use crate::dom::window::scrolling_box::{ScrollAxisState, ScrollRequirement};

impl DocumentEventHandler {
    pub(crate) fn handle_accessibility_action(
        &self,
        cx: &mut JSContext,
        node: &Node,
        request: AccessibilityActionRequest,
    ) {
        // A piece of text has its place through what is around it.
        let parent = node.GetParentElement();
        let Some(element) = node.downcast::<Element>().or(parent.as_deref()) else {
            return;
        };
        let node = element.upcast::<Node>();
        match (request.action, request.data) {
            (action @ (Action::Click | Action::Expand | Action::Collapse), _) => {
                self.is_used_by_user();
                if element.focusable_area_kind(cx).contains(FocusableAreaKind::Click) {
                    self.focus_and_scroll_to_element_for_key_event(cx, element);
                }
                // Its list opens when the mouse goes down, and not by a click.
                let menu = node
                    .downcast::<HTMLSelectElement>()
                    .filter(|select| select.is_menu());
                match menu {
                    Some(select) if action == Action::Collapse => select.hide_menu(cx),
                    Some(select)
                        if !select
                            .upcast::<HTMLElement>()
                            .is_form_element_disabled(cx.no_gc()) =>
                    {
                        select.show_menu(cx);
                    },
                    Some(_) => {},
                    None => node.click_by_key(cx),
                }
            },
            (Action::Focus, _) => self.focus_and_scroll_to_element_for_key_event(cx, element),
            (Action::Blur, _) => {
                if let Some(element) = node.downcast::<HTMLElement>() {
                    element.Blur(cx);
                }
            },
            (Action::Increment, _) => self.press_for_accessibility(cx, node, NamedKey::ArrowUp),
            (Action::Decrement, _) => self.press_for_accessibility(cx, node, NamedKey::ArrowDown),
            (Action::SetValue, Some(ActionData::Value(value))) => {
                self.is_used_by_user();
                self.set_value_for_accessibility(cx, node, DOMString::from(&*value));
            },
            (Action::SetValue, Some(ActionData::NumericValue(value))) => {
                self.is_used_by_user();
                self.set_value_for_accessibility(cx, node, DOMString::from(value.to_string()));
            },
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(selection))) => {
                let anchor = selection.anchor.character_index;
                let focus = selection.focus.character_index;
                select(node, anchor.min(focus), anchor.max(focus), focus < anchor);
            },
            (Action::ScrollIntoView, _) => {
                let axis = ScrollAxisState {
                    position: ScrollLogicalPosition::Center,
                    requirement: ScrollRequirement::IfNotVisible,
                };
                element.scroll_into_view_with_options(
                    cx,
                    ScrollBehavior::Auto,
                    axis,
                    axis,
                    None,
                    None,
                );
            },
            (Action::ShowContextMenu, _) => {
                self.open_context_menu_by_key(cx, node, Modifiers::empty());
            },
            _ => {},
        }
    }

    /// So that the page may open a window and play sound, as after a click.
    fn is_used_by_user(&self) {
        UserActivation::handle_user_activation_notification(&self.window().Document());
    }

    fn press_for_accessibility(&self, cx: &mut JSContext, node: &Node, key: NamedKey) {
        self.is_used_by_user();
        let event = KeyboardEvent {
            key: Key::Named(key),
            ..Default::default()
        };
        self.handle_key_for_control(cx, node, &event);
    }

    fn set_value_for_accessibility(&self, cx: &mut JSContext, node: &Node, value: DOMString) {
        if let Some(input) = node.downcast::<HTMLInputElement>() {
            let can_be_moved =
                matches!(*input.input_type(), InputType::Range(_) | InputType::Color(_));
            if input.ReadOnly() ||
                input.is_form_element_disabled() ||
                input.is_nontypeable() && !can_be_moved
            {
                return;
            }
            if input.SetValue(cx, value).is_ok() {
                input.commit_change_by_key(cx);
            }
        } else if let Some(area) = node.downcast::<HTMLTextAreaElement>() {
            if area.ReadOnly() || area.Disabled() {
                return;
            }
            area.SetValue(cx, value);
            let target = area.upcast::<EventTarget>();
            target.fire_bubbling_event(cx, atom!("input"));
            target.fire_bubbling_event(cx, atom!("change"));
        }
    }
}

/// Selects these characters of a field for text.
fn select(node: &Node, start: usize, end: usize, is_backward: bool) {
    let direction = Some(DOMString::from(if is_backward { "backward" } else { "forward" }));
    let units = |text: &str, count: usize| -> u32 {
        text.chars().take(count).map(|letter| letter.len_utf16() as u32).sum()
    };
    if let Some(input) = node.downcast::<HTMLInputElement>() {
        let text = String::from(input.Value());
        let _ = input.SetSelectionRange(units(&text, start), units(&text, end), direction);
    } else if let Some(area) = node.downcast::<HTMLTextAreaElement>() {
        let text = String::from(area.Value());
        let _ = area.SetSelectionRange(units(&text, start), units(&text, end), direction);
    }
}
