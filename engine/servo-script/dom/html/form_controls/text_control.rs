/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This is an abstraction used by `HTMLInputElement` and `HTMLTextAreaElement` to implement the
//! text control selection DOM API.
//!
//! <https://html.spec.whatwg.org/multipage/#textFieldSelection>

use std::cell::Ref;

use atomic_refcell::{AtomicRef, AtomicRefMut};
use embedder_traits::{EditingAction, EditingDirection, EditingMotion, ModifySelection};
use js::context::JSContext;
use layout_api::QueryMsg;
use script_bindings::domstring::TracedDOMString;
use script_bindings::inheritance::Castable;
use servo_base::text::Utf16CodeUnits;

use crate::dom::bindings::codegen::Bindings::HTMLFormElementBinding::SelectionMode;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::event::inputevent::{InputEvent, InputEventFlags};
use crate::dom::event::{EventBubbles, EventCancelable, EventFlags};
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::form_controls::text_input::{
    Lines, SelectionDirection, SelectionState, TextInput,
};
use crate::dom::document::rich_text::Column;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::focus::FocusTrigger;
use crate::dom::selection_range::RootedSelectionBoundary;
use crate::dom::text::Text;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::text_input::{EmbedderClipboardProvider, InputEventType, KeyReaction};
use crate::dom::{Element, Event};

pub(crate) trait TextControlElement {
    fn as_element(&self) -> &Element;
    fn text_input<'a>(&'a self) -> AtomicRef<'a, TextInput<EmbedderClipboardProvider>>;
    fn text_input_mut<'a>(&'a self) -> AtomicRefMut<'a, TextInput<EmbedderClipboardProvider>>;
    fn selection_api_applies(&self) -> bool;
    fn has_selectable_text(&self) -> bool;
    fn has_uncollapsed_selection(&self) -> bool;
    fn set_dirty_value_flag(&self, value: bool);
    fn select_all(&self);
    fn maybe_update_shared_selection(&self);
    /// Sanderling: the text on the page that shows the value.
    fn value_character_data(&self) -> Option<DomRoot<CharacterData>>;
    fn is_password_field(&self) -> bool {
        false
    }
    fn placeholder_text<'a>(&'a self) -> Ref<'a, TracedDOMString>;
    fn value_text(&self) -> DOMString;
    fn is_read_only_or_disabled(&self) -> bool;
    fn handle_text_content_changed(&self, cx: &mut JSContext);
    fn handle_key_reaction(&self, cx: &mut JSContext, action: KeyReaction);

    fn insert_content(&self, cx: &mut JSContext, text_content: &str) {
        self.text_input_mut().insert(text_content);
        self.handle_text_content_changed(cx);
    }

    fn remove_the_contents_of_the_selection(&self, cx: &mut JSContext) {
        self.text_input_mut().delete_selection();
        self.handle_text_content_changed(cx);
    }

    fn perform_editing_action(&self, cx: &mut JSContext, action: EditingAction) -> bool {
        // Added for Sanderling: one could type into fields that are only for reading.
        if self.is_read_only_or_disabled() {
            let changes_text = match action {
                EditingAction::InsertText(_) |
                EditingAction::InsertCompositionText(_) |
                EditingAction::Backspace(_) |
                EditingAction::Delete |
                EditingAction::DeleteWordForward |
                EditingAction::Undo |
                EditingAction::Redo => true,
                // In a field with one line it submits the form.
                EditingAction::InsertNewline | EditingAction::InsertParagraph => {
                    self.text_input().mode() == Lines::Multiple
                },
                _ => false,
            };
            if changes_text {
                return false;
            }
        }

        let canceled = self.maybe_fire_beforeinput_event_for_editing_action(cx, &action);
        if canceled {
            return false;
        }

        let selected_before = self.text_input().selection_state();
        if let EditingAction::MoveCursor(direction, motion, modify_selection) = action &&
            self.move_in_shown_lines(cx, direction, motion, modify_selection)
        {
            self.handle_key_reaction(cx, KeyReaction::RedrawSelection);
            self.note_selected_by_user(selected_before);
            return true;
        }

        let key_reaction = self.text_input_mut().perform_editing_action(action);
        if key_reaction == KeyReaction::Nothing {
            return false;
        }

        let has_moved = key_reaction == KeyReaction::RedrawSelection;
        self.handle_key_reaction(cx, key_reaction);
        if has_moved {
            self.note_selected_by_user(selected_before);
        }
        true // TODO: Return true if the action can have any effect.
    }

    /// Added for Sanderling: long lines are broken where the box ends, and the keys go through the
    /// lines as they are shown. They went from one line break of the text to the next, so that Down
    /// left out most of a paragraph. Returns false if this is not such a move.
    fn move_in_shown_lines(
        &self,
        cx: &mut JSContext,
        direction: EditingDirection,
        motion: EditingMotion,
        modify_selection: ModifySelection,
    ) -> bool {
        if !matches!(
            motion,
            EditingMotion::Line | EditingMotion::LineStartOrEnd | EditingMotion::Page
        ) {
            return false;
        }
        let (length, offset) = {
            let text_input = self.text_input();
            if text_input.mode() != Lines::Multiple {
                return false;
            }
            (text_input.len_utf16().0, text_input.edit_point_utf16_offset().0)
        };
        // The text on the page may have one line break more, for the last line.
        let text = self
            .as_element()
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::Yes)
            .find(|node| node.is::<Text>() && (length..=length + 1).contains(&node.len()));
        let Some((text, area)) =
            text.and_then(|text| text.GetParentNode().map(|parent| (text, parent)))
        else {
            return false;
        };
        if length == 0 {
            return false;
        }

        let document = self.as_element().owner_document();
        let place = RootedSelectionBoundary::new_with_utf16_offset(text.clone(), offset);
        let mut column = None;
        let new_place = if motion == EditingMotion::LineStartOrEnd {
            document.place_at_end_of_line(cx, &area, &place, direction)
        } else {
            let count = if motion == EditingMotion::Page {
                let height = f64::from(self.as_element().ClientHeight(cx));
                document.area_of_caret(cx, &place).map_or(1, |caret| {
                    (height / caret.height().to_f64_px().max(1.0)).max(1.0) as usize
                })
            } else {
                1
            };
            let mut new_place = None;
            let mut is_at_end = false;
            for _ in 0..count {
                let from = new_place.as_ref().unwrap_or(&place);
                match document.place_in_other_line(cx, &area, from, direction, &mut column) {
                    Some(next) => new_place = Some(next),
                    None => {
                        is_at_end = true;
                        break;
                    },
                }
            }
            if is_at_end && motion == EditingMotion::Page {
                column = None;
                let end = match direction {
                    EditingDirection::Forward => length,
                    EditingDirection::Backward => 0,
                };
                new_place = Some(RootedSelectionBoundary::new_with_utf16_offset(
                    text.clone(),
                    end,
                ));
            }
            new_place
        };
        let Some(new_place) = new_place.filter(|place| place.container == text) else {
            // In the first line, Up goes to its start, and Down in the last one to its end.
            return false;
        };
        document.set_caret_column(column.map(|x| Column {
            node: Dom::from_ref(&*text),
            offset: new_place.offset,
            x,
        }));
        self.text_input_mut()
            .move_edit_point_to(Utf16CodeUnits(new_place.offset.min(length)), modify_selection);
        true
    }

    /// Returns true if and only if the editing action should be canceled.
    fn maybe_fire_beforeinput_event_for_editing_action(
        &self,
        cx: &mut JSContext,
        action: &EditingAction,
    ) -> bool {
        let (data, event_type) = match action {
            EditingAction::InsertText(text) => (Some(text.as_str()), InputEventType::InsertText),
            EditingAction::InsertCompositionText(text) => {
                (Some(text.as_str()), InputEventType::InsertCompositionText)
            },
            EditingAction::Backspace(_) => (None, InputEventType::DeleteContentBackward),
            EditingAction::Delete | EditingAction::DeleteWordForward => (None, InputEventType::DeleteContentForward),
            EditingAction::Undo if self.text_input().can_undo(false) => {
                (None, InputEventType::HistoryUndo)
            },
            EditingAction::Redo if self.text_input().can_undo(true) => {
                (None, InputEventType::HistoryRedo)
            },
            EditingAction::InsertNewline | EditingAction::InsertParagraph
                if self.text_input().mode() == Lines::Multiple =>
            {
                (None, InputEventType::InsertLineBreak)
            },
            _ => return false,
        };
        let is_canceled = self.fire_beforeinput_event(cx, data, event_type);
        // Sanderling: React makes its `onBeforeInput` from this event.
        if !is_canceled && let EditingAction::InsertText(text) = action {
            let element = self.as_element();
            return !element.owner_document().fire_text_input_event(
                cx,
                element.upcast(),
                &DOMString::from(text.as_str()),
            );
        }
        is_canceled
    }

    /// <https://w3c.github.io/uievents/#event-type-beforeinput>
    /// Returns true if and only if the beforeinput event flags indicate cancelation or the text
    /// control was hidden in the event listener.
    fn fire_beforeinput_event(
        &self,
        cx: &mut JSContext,
        data: Option<&str>,
        input_type: InputEventType,
    ) -> bool {
        let target = self.as_element().upcast::<EventTarget>();
        let global = target.global();
        let window = global.as_window();
        let mut flags = InputEventFlags::BUBBLES;
        if input_type.is_beforeinput_cancelable() {
            flags |= InputEventFlags::CANCELABLE;
        }
        if input_type.is_composing() {
            flags |= InputEventFlags::COMPOSING;
        }
        let event = InputEvent::new(
            cx,
            window,
            None,
            atom!("beforeinput"),
            flags,
            Some(window),
            0,
            data.map(DOMString::from),
            input_type.as_str().into(),
        );
        let event = event.upcast::<Event>();
        event.set_composed(true);
        event.fire(cx, target);
        let flags = event.flags();
        // We need to check if the event listener hid the text control during execution, so we
        // do a layout reflow.
        // Sanderling: `is_being_rendered_or_delegates_rendering` inspects layout boxes.
        window.layout_reflow(cx, QueryMsg::BoxTreeQuery);
        let node = self.as_element().upcast::<Node>();
        flags.intersects(EventFlags::Canceled) ||
            !node.is_being_rendered_or_delegates_rendering(None)
    }

    /// <https://w3c.github.io/uievents/#event-type-input>
    ///
    /// Changed for Sanderling: Servo fired this event in a task of its own. A page that kept the text
    /// itself (React) could write its older text back before it heard of the new letter, which was
    /// then lost: Walmart's search got "birs" instead of "birds". Other browsers fire it at once.
    fn fire_input_event(
        &self,
        cx: &mut JSContext,
        data: Option<String>,
        input_type: InputEventType,
    ) {
        let element = self.as_element();
        element.owner_document().note_edit();
        let target = DomRoot::from_ref(element.upcast::<EventTarget>());
        let global = target.global();
        let window = global.as_window();
        let mut flags = InputEventFlags::BUBBLES;
        if input_type.is_composing() {
            flags |= InputEventFlags::COMPOSING;
        }
        let event = InputEvent::new(
            cx,
            window,
            None,
            atom!("input"),
            flags,
            Some(window),
            0,
            data.map(DOMString::from),
            input_type.as_str().into(),
        );
        let event = event.upcast::<Event>();
        event.set_composed(true);
        event.fire(cx, &target);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-select>
    fn dom_select(&self, cx: &mut JSContext) {
        // Step 1: If this element is an input element, and either select() does not apply
        // to this element or the corresponding control has no selectable text, return.
        if !self.has_selectable_text() {
            return;
        }

        // See <https://github.com/servo/servo/issues/47753>:
        // This behavior isn't specified, but all browsers seem to focus an input element
        // when you perform a programmatic text selection in that element.
        self.as_element()
            .upcast::<Node>()
            .run_the_focusing_steps(cx, None, FocusTrigger::Script);

        // Step 2 : Set the selection range with 0 and infinity.
        self.set_range(
            Some(Utf16CodeUnits(0)),
            Some(Utf16CodeUnits(u32::MAX)),
            None,
            None,
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectionstart>
    fn dom_start(&self) -> Option<Utf16CodeUnits> {
        // Step 1
        if !self.selection_api_applies() {
            return None;
        }

        // Steps 2-3
        Some(self.start())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectionstart>
    fn set_dom_start(&self, start: Option<Utf16CodeUnits>) -> ErrorResult {
        // Step 1: If this element is an input element, and selectionStart does not apply
        // to this element, throw an "InvalidStateError" DOMException.
        if !self.selection_api_applies() {
            return Err(Error::InvalidState(Some(
                "Selection API does not apply to input element".into(),
            )));
        }

        // Step 2: Let end be the value of this element's selectionEnd attribute.
        let mut end = self.end();

        // Step 3: If end is less than the given value, set end to the given value.
        match start {
            Some(start) if end < start => end = start,
            _ => {},
        }

        // Step 4: Set the selection range with the given value, end, and the value of
        // this element's selectionDirection attribute.
        self.set_range(start, Some(end), Some(self.direction()), None);
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectionend>
    fn dom_end(&self) -> Option<Utf16CodeUnits> {
        // Step 1: If this element is an input element, and selectionEnd does not apply to
        // this element, return null.
        if !self.selection_api_applies() {
            return None;
        }

        // Step 2: If there is no selection, return the code unit offset within the
        // relevant value to the character that immediately follows the text entry cursor.
        // Step 3: Return the code unit offset within the relevant value to the character
        // that immediately follows the end of the selection.
        Some(self.end())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectionend>
    fn set_dom_end(&self, end: Option<Utf16CodeUnits>) -> ErrorResult {
        // Step 1: If this element is an input element, and selectionEnd does not apply to
        // this element, throw an "InvalidStateError" DOMException.
        if !self.selection_api_applies() {
            return Err(Error::InvalidState(Some(
                "Selection API does not apply to input element".into(),
            )));
        }

        // Step 2: Set the selection range with the value of this element's selectionStart
        // attribute, the given value, and the value of this element's selectionDirection
        // attribute.
        self.set_range(Some(self.start()), end, Some(self.direction()), None);
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectiondirection>
    fn dom_direction(&self) -> Option<DOMString> {
        // Step 1
        if !self.selection_api_applies() {
            return None;
        }

        Some(DOMString::from(self.direction()))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-selectiondirection>
    fn set_dom_direction(&self, direction: Option<DOMString>) -> ErrorResult {
        // Step 1
        if !self.selection_api_applies() {
            return Err(Error::InvalidState(Some(
                "Selection API does not apply to input element".into(),
            )));
        }

        // Step 2
        self.set_range(
            Some(self.start()),
            Some(self.end()),
            direction.map(SelectionDirection::from),
            None,
        );
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-setselectionrange>
    fn set_dom_range(
        &self,
        start: Utf16CodeUnits,
        end: Utf16CodeUnits,
        direction: Option<DOMString>,
    ) -> ErrorResult {
        // Step 1
        if !self.selection_api_applies() {
            return Err(Error::InvalidState(Some(
                "Selection API does not apply to input element".into(),
            )));
        }

        // Step 2
        self.set_range(
            Some(start),
            Some(end),
            direction.map(SelectionDirection::from),
            None,
        );
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-textarea/input-setrangetext>
    fn set_dom_range_text(
        &self,
        cx: &mut JSContext,
        replacement: DOMString,
        start: Option<Utf16CodeUnits>,
        end: Option<Utf16CodeUnits>,
        selection_mode: SelectionMode,
    ) -> ErrorResult {
        // Step 1: If this element is an input element, and setRangeText() does not apply
        // to this element, throw an "InvalidStateError" DOMException.
        if !self.selection_api_applies() {
            return Err(Error::InvalidState(Some(
                "Selection API does not apply to input element".into(),
            )));
        }

        // Step 2: Set this element's dirty value flag to true.
        self.set_dirty_value_flag(true);

        // Step 3: If the method has only one argument, then let start and end have the
        // values of the selectionStart attribute and the selectionEnd attribute
        // respectively.
        //
        // Otherwise, let start, end have the values of the second and third arguments
        // respectively.
        let mut selection_start = self.start();
        let mut selection_end = self.end();
        let mut start = start.unwrap_or(selection_start);
        let mut end = end.unwrap_or(selection_end);

        // Step 4: If start is greater than end, then throw an "IndexSizeError"
        // DOMException.
        if start > end {
            return Err(Error::IndexSize(Some(
                "Input element's start index cannot be greater than its end index".into(),
            )));
        }

        // Save the original selection state to later pass to set_selection_range, because we will
        // change the selection state in order to replace the text in the range.
        let original_selection_state = self.text_input().selection_state();

        // Step 5: If start is greater than the length of the relevant value of the text
        // control, then set it to the length of the relevant value of the text control.
        let content_length = self.text_input().len_utf16();
        if start > content_length {
            start = content_length;
        }

        // Step 6: If end is greater than the length of the relevant value of the text
        // control, then set it to the length of the relevant value of the text controlV
        if end > content_length {
            end = content_length;
        }

        // Step 7: Let selection start be the current value of the selectionStart
        // attribute.
        // Step 8: Let selection end be the current value of the selectionEnd attribute.
        //
        // NOTE: These were assigned above.

        {
            // Step 9: If start is less than end, delete the sequence of code units within
            // the element's relevant value starting with the code unit at the startth
            // position and ending with the code unit at the (end-1)th position.
            //
            // Step: 10: Insert the value of the first argument into the text of the
            // relevant value of the text control, immediately before the startth code
            // unit.
            let mut text_input = self.text_input_mut();
            text_input.set_selection_range_utf16(start, end, SelectionDirection::None);
            text_input.replace_selection(&replacement);
        }

        // Step 11: Let *new length* be the length of the value of the first argument.
        //
        // Must come before the text_input.replace_selection() call, as replacement gets moved in
        // that call.
        let new_length = replacement.len_utf16();

        // Step 12: Let new end be the sum of start and new length.
        let new_end = start + new_length;

        // Step 13: Run the appropriate set of substeps from the following list:
        match selection_mode {
            // ↪ If the fourth argument's value is "select"
            //     Let selection start be start.
            //     Let selection end be new end.
            SelectionMode::Select => {
                selection_start = start;
                selection_end = new_end;
            },

            // ↪ If the fourth argument's value is "start"
            //     Let selection start and selection end be start.
            SelectionMode::Start => {
                selection_start = start;
                selection_end = start;
            },

            // ↪ If the fourth argument's value is "end"
            //     Let selection start and selection end be new end
            SelectionMode::End => {
                selection_start = new_end;
                selection_end = new_end;
            },

            //  ↪ If the fourth argument's value is "preserve"
            // If the method has only one argument
            SelectionMode::Preserve => {
                // Sub-step 1: Let old length be end minus start.
                let old_length = end.saturating_sub(start);

                // Sub-step 2: Let delta be new length minus old length.
                // Sub-step 3: If selection start is greater than end, then increment it
                // by delta. (If delta is negative, i.e. the new text is shorter than the
                // old text, then this will decrease the value of selection start.)
                //
                // Otherwise: if selection start is greater than start, then set it to
                // start. (This snaps the start of the selection to the start of the new
                // text if it was in the middle of the text that it replaced.)
                if selection_start > end {
                    selection_start = selection_start + new_length - old_length;
                } else if selection_start > start {
                    selection_start = start;
                }

                // Sub-step 4: If selection end is greater than end, then increment it by
                // delta in the same way.
                //
                // Otherwise: if selection end is greater than start, then set it to new
                // end. (This snaps the end of the selection to the end of the new text if
                // it was in the middle of the text that it replaced.)
                if selection_end > end {
                    selection_end = selection_end + new_length - old_length;
                } else if selection_end > start {
                    selection_end = new_end;
                }
            },
        }

        // Step 14: Set the selection range with selection start and selection end.
        self.set_range(
            Some(selection_start),
            Some(selection_end),
            None,
            Some(original_selection_state),
        );
        self.handle_text_content_changed(cx);
        Ok(())
    }

    fn start(&self) -> Utf16CodeUnits {
        self.text_input().selection_start_utf16()
    }

    fn end(&self) -> Utf16CodeUnits {
        self.text_input().selection_end_utf16()
    }

    fn direction(&self) -> SelectionDirection {
        self.text_input().selection_direction()
    }

    /// <https://html.spec.whatwg.org/multipage/#set-the-selection-range>
    fn set_range(
        &self,
        start: Option<Utf16CodeUnits>,
        end: Option<Utf16CodeUnits>,
        direction: Option<SelectionDirection>,
        original_selection_state: Option<SelectionState>,
    ) {
        let original_selection_state =
            original_selection_state.unwrap_or_else(|| self.text_input().selection_state());

        // To set the selection range with an integer or null start, an integer or null or
        // the special value infinity end, and optionally a string direction, run the
        // following steps:
        //
        // Step 1: If start is null, let start be 0.
        let start = start.unwrap_or_default();

        // Step 2: If end is null, let end be 0.
        let end = end.unwrap_or_default();

        // Step 3: Set the selection of the text control to the sequence of code units
        // within the relevant value starting with the code unit at the startth position
        // (in logical order) and ending with the code unit at the (end-1)th position.
        // Arguments greater than the length of the relevant value of the text control
        // (including the special value infinity) must be treated as pointing at the end
        // of the text control. If end is less than or equal to start, then the start of
        // the selection and the end of the selection must both be placed immediately
        // before the character with offset end. In UAs where there is no concept of an
        // empty selection, this must set the cursor to be just before the character with
        // offset end.
        //
        // Step 4: If direction is not identical to either "backward" or "forward", or if
        // the direction argument was not given, set direction to "none".
        //
        // Step 5: Set the selection direction of the text control to direction.
        self.text_input_mut().set_selection_range_utf16(
            start,
            end,
            direction.unwrap_or(SelectionDirection::None),
        );

        // Step 6: If the previous steps caused the selection of the text control to be
        // modified (in either extent or direction), then queue an element task on the
        // user interaction task source given the element to fire an event named select at
        // the element, with the bubbles attribute initialized to true.
        if self.text_input().selection_state() == original_selection_state {
            return;
        }

        let element = self.as_element();
        element
            .owner_global()
            .task_manager()
            .user_interaction_task_source()
            .queue_event(
                element.upcast::<EventTarget>(),
                atom!("select"),
                EventBubbles::Bubbles,
                EventCancelable::NotCancelable,
            );
        self.maybe_update_shared_selection();
    }

    /// Added for Sanderling: tells the page that the user has selected something, with the mouse
    /// or the keyboard, as the other browsers do. `before` is what was selected until now.
    fn note_selected_by_user(&self, before: SelectionState) {
        if !self.has_uncollapsed_selection() || self.text_input().selection_state() == before {
            return;
        }
        let element = self.as_element();
        element
            .owner_global()
            .task_manager()
            .user_interaction_task_source()
            .queue_event(
                element.upcast::<EventTarget>(),
                atom!("select"),
                EventBubbles::Bubbles,
                EventCancelable::NotCancelable,
            );
    }
}
