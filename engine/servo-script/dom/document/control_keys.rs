/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what the keys do on the controls of forms, and the key for the context
//! menu. Servo had none of this, so lists, sliders and radio buttons needed the mouse. All of it is
//! as in Chromium.

use std::time::{Duration, Instant};

use embedder_traits::{Cursor, MouseButton};
use html5ever::local_name;
use euclid::{Point2D, Vector2D};
use js::context::JSContext;
use keyboard_types::{Key, KeyboardEvent as KeyboardTypesEvent, Modifiers, NamedKey};
use script_bindings::codegen::GenericBindings::HTMLInputElementBinding::HTMLInputElementMethods;
use script_bindings::codegen::GenericBindings::HTMLOptionElementBinding::HTMLOptionElementMethods;
use script_bindings::codegen::GenericBindings::HTMLSelectElementBinding::HTMLSelectElementMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::{GetRootNodeOptions, NodeMethods};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::inheritance::Castable;
use script_bindings::root::DomRoot;

use crate::dom::node::Node;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::document::document_event_handler::DocumentEventHandler;
use crate::dom::html::form_controls::htmlformelement::FormControl;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::htmlselectelement::HTMLSelectElement;
use crate::dom::html::form_controls::input_type::radio_input_type::radio_group_iter;
use crate::dom::html::form_controls::input_type::{InputType, ValueChangeEvents};
use crate::dom::inputevent::HitTestResult;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgaelement::SVGAElement;
use crate::dom::types::{Element, HTMLElement};

/// Letters typed this close together look for one option.
const TYPING_PAUSE: Duration = Duration::from_secs(1);

/// How many options Page Down goes on.
const PAGE_OF_OPTIONS: usize = 3;

const IS_MAC: bool = cfg!(target_os = "macos");

/// What has been typed to find an option.
#[derive(Default, MallocSizeOf)]
pub(crate) struct TypeAhead {
    text: String,
    last: Option<Instant>,
}

impl TypeAhead {
    fn is_going_on(&self) -> bool {
        self.last.is_some_and(|last| last.elapsed() < TYPING_PAUSE)
    }

    /// Returns what to look for, and whether to start after the current option.
    fn add(&mut self, letters: &str) -> (String, bool) {
        if !self.is_going_on() {
            self.text.clear();
        }
        self.last = Some(Instant::now());
        self.text.push_str(&letters.to_lowercase());
        let mut all = self.text.chars();
        let first = all.next();
        // The same letter again and again goes through all that begin with it.
        if let Some(first) = first && all.all(|letter| letter == first) {
            return (first.to_string(), true);
        }
        (self.text.clone(), false)
    }
}

impl DocumentEventHandler {
    /// Returns whether the key did something, so that it does nothing else.
    pub(crate) fn handle_key_for_control(
        &self,
        cx: &mut JSContext,
        node: &Node,
        event: &KeyboardTypesEvent,
    ) -> bool {
        let is_menu_key = event.key == Key::Named(NamedKey::ContextMenu) ||
            (event.key == Key::Named(NamedKey::F10) && event.modifiers == Modifiers::SHIFT);
        if is_menu_key {
            self.open_context_menu_by_key(cx, node, event.modifiers);
            return true;
        }
        if let Some(select) = node.downcast::<HTMLSelectElement>() {
            return self.handle_key_for_select(cx, select, event);
        }
        let Some(input) = node.downcast::<HTMLInputElement>() else {
            return false;
        };
        if input.is_form_element_disabled() {
            return false;
        }
        let is_plain = event.modifiers.is_empty();
        let input_type = input.input_type();
        match &*input_type {
            InputType::Checkbox(_) | InputType::Radio(_) | InputType::Range(_)
                if event.key == Key::Named(NamedKey::Enter) =>
            {
                drop(input_type);
                input.implicit_submission(cx);
                true
            },
            InputType::Radio(_) if is_plain => {
                drop(input_type);
                self.move_in_radio_group(cx, input, &event.key)
            },
            InputType::Range(_) if is_plain => {
                drop(input_type);
                self.move_slider(cx, input, &event.key)
            },
            InputType::Number(_) |
            InputType::Date(_) |
            InputType::Month(_) |
            InputType::Week(_) |
            InputType::Time(_) |
            InputType::DatetimeLocal(_)
                if is_plain =>
            {
                drop(input_type);
                let is_up = match event.key {
                    Key::Named(NamedKey::ArrowUp) => true,
                    Key::Named(NamedKey::ArrowDown) => false,
                    _ => return false,
                };
                if input.ReadOnly() {
                    return true;
                }
                let before = input.Value();
                input.step_by_key(cx, is_up);
                if input.Value() != before {
                    input.commit_change_by_key(cx);
                }
                true
            },
            _ => false,
        }
    }

    fn move_in_radio_group(&self, cx: &mut JSContext, input: &HTMLInputElement, key: &Key) -> bool {
        let is_rtl = is_right_to_left(cx, input.upcast());
        let is_forward = match key {
            Key::Named(NamedKey::ArrowDown) => true,
            Key::Named(NamedKey::ArrowUp) => false,
            Key::Named(NamedKey::ArrowRight) => !is_rtl,
            Key::Named(NamedKey::ArrowLeft) => is_rtl,
            _ => return false,
        };
        let group = focusable_radio_group(cx, input);
        let Some(index) = group.iter().position(|other| &**other == input) else {
            return true;
        };
        let count = group.len();
        let next = &group[(index + if is_forward { 1 } else { count - 1 }) % count];
        if &**next == input {
            return true;
        }
        let element: &Element = next.upcast();
        self.focus_and_scroll_to_element_for_key_event(cx, element);
        next.upcast::<Node>().click_by_key(cx);
        true
    }

    fn move_slider(&self, cx: &mut JSContext, input: &HTMLInputElement, key: &Key) -> bool {
        let (Some(minimum), Some(maximum)) = (input.minimum(), input.maximum()) else {
            return false;
        };
        let range = (maximum - minimum).max(0.0);
        let step = input.allowed_value_step().unwrap_or(range / 100.0);
        let big_step = (range / 10.0).max(step);
        let is_rtl = is_right_to_left(cx, input.upcast());
        let before = input.ValueAsNumber();
        let value = match key {
            Key::Named(NamedKey::ArrowUp) => before + step,
            Key::Named(NamedKey::ArrowDown) => before - step,
            Key::Named(NamedKey::ArrowRight) if is_rtl => before - step,
            Key::Named(NamedKey::ArrowLeft) if is_rtl => before + step,
            Key::Named(NamedKey::ArrowRight) => before + step,
            Key::Named(NamedKey::ArrowLeft) => before - step,
            Key::Named(NamedKey::PageUp) => before + big_step,
            Key::Named(NamedKey::PageDown) => before - big_step,
            Key::Named(NamedKey::Home) => minimum,
            Key::Named(NamedKey::End) => maximum,
            _ => return false,
        };
        let value = without_rest(value.clamp(minimum, minimum + range));
        let _ = input.SetValueAsNumber(cx, value);
        if input.ValueAsNumber() != before {
            input.commit_change_by_key(cx);
        }
        true
    }

    fn handle_key_for_select(
        &self,
        cx: &mut JSContext,
        select: &HTMLSelectElement,
        event: &KeyboardTypesEvent,
    ) -> bool {
        if select.is_form_element_disabled() {
            return false;
        }
        let is_multiple = select.Multiple();
        let is_arrow = matches!(
            event.key,
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp)
        );
        let modifiers = event.modifiers;
        if !select.is_menu() {
            // The options are on the page already.
        } else if (is_arrow && (modifiers == Modifiers::ALT || (IS_MAC && modifiers.is_empty()))) ||
            (event.key == Key::Named(NamedKey::F4) && modifiers.is_empty())
        {
            select.show_menu(cx);
            return true;
        }
        if modifiers.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META) {
            return false;
        }

        // Which options there are, and the one that the keys go on from.
        let mut options = Vec::new();
        let mut selected = Vec::new();
        for (index, option) in select.list_of_options(cx.no_gc()).enumerate() {
            if option.Selected() {
                selected.push(index);
            }
            options.push((
                !option.is_option_disabled(cx.no_gc()),
                option.displayed_label().to_string(),
            ));
        }
        let is_enabled = |index: &usize| options[*index].0;
        let current = if is_multiple {
            self.last_option
                .get()
                .filter(|index| selected.contains(index))
                .or(selected.last().copied())
        } else {
            selected.first().copied()
        };
        let after = |count: usize| {
            let start = current.map_or(0, |current| current + 1);
            let mut enabled = (start..options.len()).filter(is_enabled);
            let first = enabled.next();
            enabled.take(count - 1).last().or(first)
        };
        let before = |count: usize| {
            let mut enabled = (0..current.unwrap_or(options.len())).rev().filter(is_enabled);
            let first = enabled.next();
            enabled.take(count - 1).last().or(first)
        };
        let next = match &event.key {
            Key::Named(NamedKey::Enter) => {
                if select.is_menu() {
                    select.show_menu(cx);
                } else if let Some(form) = select.form_owner() {
                    form.submit_implicitly(cx);
                }
                return true;
            },
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => after(1),
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => before(1),
            Key::Named(NamedKey::PageDown) => after(PAGE_OF_OPTIONS),
            Key::Named(NamedKey::PageUp) => before(PAGE_OF_OPTIONS),
            Key::Named(NamedKey::Home) => (0..options.len()).find(is_enabled),
            Key::Named(NamedKey::End) => (0..options.len()).rev().find(is_enabled),
            Key::Character(letters) => {
                let mut type_ahead = self.type_ahead.borrow_mut();
                if letters == " " && !type_ahead.is_going_on() {
                    drop(type_ahead);
                    if select.is_menu() {
                        select.show_menu(cx);
                    }
                    return true;
                }
                let (text, is_after) = type_ahead.add(letters);
                let start = match current {
                    Some(current) if is_after => current + 1,
                    Some(current) => current,
                    None => 0,
                };
                let count = options.len();
                (0..count)
                    .map(|index| (start + index) % count)
                    .filter(is_enabled)
                    .find(|index| options[*index].1.trim().to_lowercase().starts_with(&text))
            },
            _ => return false,
        };
        let Some(next) = next else {
            return true;
        };
        self.last_option.set(Some(next));
        if is_multiple && modifiers == Modifiers::SHIFT && !matches!(event.key, Key::Character(_)) {
            if !selected.contains(&next) {
                selected.push(next);
            }
        } else {
            selected = vec![next];
        }
        select.choose_options(cx, selected);
        true
    }

    /// Below the start of what has the focus, so that the menu does not cover it.
    pub(super) fn open_context_menu_by_key(&self, cx: &mut JSContext, node: &Node, modifiers: Modifiers) {
        let document = self.window().Document();
        // The body has the keys if nothing has the focus.
        let element = node
            .downcast::<Element>()
            .filter(|element| {
                document.GetBody().as_deref().map(|body| body.upcast()) != Some(*element) &&
                    document.GetDocumentElement().as_deref() != Some(*element)
            });
        let (width, height) = (
            self.window().InnerWidth() as f32,
            self.window().InnerHeight() as f32,
        );
        let place = element
            .and_then(|element| element.upcast::<Node>().border_box(cx))
            .map_or(Point2D::new(1.0, 1.0), |place| {
                let x = place.min_x().to_f32_px() + (place.size.width.to_f32_px() / 2.0).min(16.0);
                let y = place.min_y().to_f32_px() + place.size.height.to_f32_px() / 2.0;
                Point2D::new(
                    x.clamp(0.0, (width - 1.0).max(0.0)),
                    y.clamp(0.0, (height - 1.0).max(0.0)),
                )
            });
        let scrolled = Vector2D::new(
            self.window().ScrollX(cx) as f32,
            self.window().ScrollY(cx) as f32,
        );
        let document = self.window().Document();
        let hit_test_result = HitTestResult {
            node: DomRoot::from_ref(node),
            dom_position_for_selection: document.spelling().caret(&document),
            cursor: Cursor::Default,
            point_in_node: Point2D::zero(),
            point_in_frame: place,
            point_relative_to_initial_containing_block: place + scrolled,
        };
        // Shift is part of the key here, and does not ask for the browser's own menu.
        self.show_context_menu_at(
            cx,
            node.upcast(),
            &hit_test_result,
            modifiers - Modifiers::SHIFT,
            MouseButton::None,
            Default::default(),
        );
    }
}

/// 0.5 and a step of 0.1 make 0.6, and not 0.6000000000000001.
fn without_rest(value: f64) -> f64 {
    const PLACES: f64 = 1e10;
    if value.abs() > 1e5 {
        return value;
    }
    (value * PLACES).round() / PLACES
}

fn is_right_to_left(cx: &mut JSContext, element: &Element) -> bool {
    element
        .style(cx)
        .is_some_and(|style| !style.writing_mode.is_bidi_ltr())
}

/// The members of a radio button's group that the keys can go to, in the order of the page.
fn focusable_radio_group(
    cx: &mut JSContext,
    input: &HTMLInputElement,
) -> Vec<DomRoot<HTMLInputElement>> {
    let root = input
        .upcast::<Node>()
        .GetRootNode(&GetRootNodeOptions::empty());
    let form = input.form_owner();
    let name = input.radio_group_name();
    let all: Vec<_> = radio_group_iter(input, name.as_ref(), form.as_deref(), &root).collect();
    all.into_iter()
        .filter(|other| other.upcast::<Element>().is_focusable_area(cx))
        .collect()
}

/// Whether Tab stops at a radio button: a group has only one such place. That is the chosen one, or
/// the first if there is none, but never another one than that with the focus.
pub(crate) fn is_radio_group_stop(cx: &mut JSContext, input: &HTMLInputElement) -> bool {
    if input.radio_group_name().is_none() {
        return true;
    }
    let group = focusable_radio_group(cx, input);
    let document = input.owner_document();
    let focused = document
        .focus_handler()
        .focused_area()
        .element()
        .map(DomRoot::from_ref);
    let has_focus = |other: &DomRoot<HTMLInputElement>| {
        focused.as_deref() == Some(other.upcast::<Element>())
    };
    let stop = group
        .iter()
        .find(|other| has_focus(other))
        .or_else(|| group.iter().find(|other| other.Checked()))
        .or_else(|| group.first());
    stop.is_none_or(|stop| &**stop == input)
}

/// Whether Enter, and the space bar, click on an element.
pub(crate) fn clicking_keys(element: &Element) -> (bool, bool) {
    use crate::dom::types::{HTMLAnchorElement, HTMLAreaElement, HTMLLabelElement};
    if element.as_maybe_activatable().is_none() {
        return (false, false);
    }
    if element.is::<HTMLAnchorElement>() ||
        element.is::<HTMLAreaElement>() ||
        element.is::<SVGAElement>()
    {
        // The space bar scrolls the page.
        return (true, false);
    }
    if element.is::<HTMLLabelElement>() {
        return (false, false);
    }
    if element.is::<HTMLElement>() &&
        element.local_name() == &local_name!("summary") &&
        !element
            .downcast::<HTMLElement>()
            .is_some_and(HTMLElement::is_a_summary_for_its_parent_details)
    {
        return (false, false);
    }
    if let Some(input) = element.downcast::<HTMLInputElement>() {
        return match *input.input_type() {
            InputType::Checkbox(_) | InputType::Radio(_) => (false, true),
            InputType::Button(_) |
            InputType::Submit(_) |
            InputType::Reset(_) |
            InputType::Image(_) |
            InputType::File(_) |
            InputType::Color(_) => (true, true),
            _ => (false, false),
        };
    }
    (true, true)
}

impl HTMLInputElement {
    /// Up and Down in a field for a number or a date.
    pub(super) fn step_by_key(&self, cx: &mut JSContext, is_up: bool) {
        // Without a step of its own, one goes by the usual one.
        if self.allowed_value_step().is_none() {
            let step = if is_up { 1.0 } else { -1.0 };
            let value = self.ValueAsNumber();
            let mut value = if value.is_nan() { 0.0 } else { value } + step;
            if let Some(maximum) = self.maximum() {
                value = value.min(maximum);
            }
            if let Some(minimum) = self.minimum() {
                value = value.max(minimum);
            }
            let _ = self.SetValueAsNumber(cx, value);
        } else if is_up {
            let _ = self.StepUp(cx, 1);
        } else {
            let _ = self.StepDown(cx, 1);
        }
        let value = self.ValueAsNumber();
        if without_rest(value) != value && !value.is_nan() {
            let _ = self.SetValueAsNumber(cx, without_rest(value));
        }
    }

    pub(super) fn commit_change_by_key(&self, cx: &mut JSContext) {
        self.owner_document().note_edit();
        self.set_user_validity(cx.no_gc(), true);
        self.fire_value_change_events(cx, ValueChangeEvents::Input | ValueChangeEvents::Change);
    }
}

impl Node {
    /// As the mouse does it.
    pub(crate) fn click_by_key(&self, cx: &mut JSContext) {
        self.fire_synthetic_pointer_event(cx, stylo_atoms::atom!("click"), true);
    }
}
