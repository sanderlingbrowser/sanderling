/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::rc::Rc;

use app_units::Au;
use embedder_traits::{
    ClipboardAction, ClipboardContents, ClipboardFiles, EditingAction, EditingDirection, EditingMotion,
    EmbedderControlResponse, EmbedderMsg, FilePickerRequest, InputEventResult, ModifySelection,
    MouseButton, SelectedFile,
};
use js::context::{JSContext, NoGC};
use keyboard_types::{
    CompositionEvent, CompositionState, Key, KeyState, KeyboardEvent as KeyboardTypesEvent,
    Modifiers, NamedKey, ShortcutMatcher,
};
use layout_api::{QueryMsg, SegmentGranularity};
use net_traits::CoreResourceMsg;
use net_traits::filemanager_thread::FileManagerThreadMsg;
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::EventBinding::EventMethods;
use script_bindings::codegen::GenericBindings::HTMLElementBinding::HTMLElementMethods;
use script_bindings::codegen::GenericBindings::MouseEventBinding::MouseEventMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::codegen::GenericBindings::SelectionBinding::SelectionMethods;
use script_bindings::codegen::GenericBindings::UIEventBinding::UIEventMethods as _;
use script_bindings::dom::UnrootedDom;
use script_bindings::inheritance::Castable;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use servo_base::generic_channel::{GenericCallback, GenericSend};

use crate::dom::clipboard::clean_html::{clean_html, clean_html_to_paste};
use crate::dom::clipboard::copied_html::copied_html;
use crate::dom::clipboardevent::ClipboardEventType;
use crate::dom::event::{EventBubbles, EventCancelable};
use crate::dom::execcommand::basecommand::CommandName;
use crate::dom::execcommand::commands::inserthtml::can_paste_html;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::rich_text::Input;
use crate::dom::inputevent::HitTestResult;
use crate::dom::selection_range::{RootedSelectionBoundary, SelectionRange};
use crate::dom::text_control::TextControlElement;
use crate::dom::text_input::{InputEventType, KeyReaction, Lines};
use crate::dom::types::{
    ClipboardEvent, DataTransfer, Event, EventTarget, HTMLHtmlElement, HTMLInputElement,
    HTMLTextAreaElement, MouseEvent, UIEvent,
};
use crate::dom::{Document, Node, NodeTraits};
use crate::drag::document_selection_drag::{
    DocumentDragSegment, DocumentSelectionDragHandler, adjust_anchor_for_user_select,
};
use crate::drag::drag_data_store::{DragDataStore, Kind, Mode};
use crate::drag::drag_gesture::{DragGesture, DragHandler};

#[cfg(target_os = "macos")]
pub(crate) const CMD_OR_CONTROL: Modifiers = Modifiers::META;
#[cfg(not(target_os = "macos"))]
pub(crate) const CMD_OR_CONTROL: Modifiers = Modifiers::CONTROL;

#[cfg(target_os = "macos")]
pub(crate) const ALT_OR_CONTROL: Modifiers = Modifiers::ALT;
#[cfg(not(target_os = "macos"))]
pub(crate) const ALT_OR_CONTROL: Modifiers = Modifiers::CONTROL;

/// Sanderling: What is pasted.
pub(crate) struct Content {
    text: String,
    /// The same with formats, which has nothing in it that could do something.
    html: Option<String>,
    /// Whether it is inserted with them. The events tell about them in any case.
    takes_formats: bool,
}

/// A selection action to use when handling mouse button events.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MouseButtonSelectionAction {
    /// Select a single selection focus node position. This is created via single primary click
    /// or middle clicks.
    MoveCursor,
    /// Select a range at the target point. This is created via double and triple primary clicks.
    SelectRange(SegmentGranularity),
}

impl MouseButtonSelectionAction {
    pub(crate) fn from_mouse_event(mouse_event: &MouseEvent) -> Option<Self> {
        match mouse_event.button() {
            MouseButton::Primary => {}, // continue below
            MouseButton::Auxiliary => return Some(Self::MoveCursor),
            _ => return None,
        }

        // We currently don't do anything for higher click counts, but some platforms do.
        // For example on desktop linux, 4+ click cycle back starting at same as single click:
        // ```
        // const MAX_CLICKS: i32 = 3;
        // let click_count = (click_count - 1) % MAX_CLICKS + 1;
        // ```
        // We should re-examine this when implementing support for platform-specific editing
        // behaviors.
        let click_count = mouse_event.upcast::<UIEvent>().Detail();
        match click_count {
            1 => Some(Self::MoveCursor),
            2 => Some(Self::SelectRange(SegmentGranularity::Word)),
            3 => Some(Self::SelectRange(SegmentGranularity::HardLineBreak)),
            _ => None,
        }
    }
}

impl Document {
    pub(crate) fn editing_context(&self, no_gc: &NoGC, node: &Node) -> EditingContext {
        if let Ok(editing_context) = EditingContext::try_from(node) {
            return editing_context;
        }

        let mut current_node = UnrootedDom::from_ref(node, no_gc);
        while let Some(parent) = current_node.parent_in_flat_tree(no_gc).into_parent() {
            if let Ok(editing_context) = EditingContext::try_from(&**parent) {
                return editing_context;
            }
            current_node = parent;
        }

        EditingContext::Document(DomRoot::from_ref(self))
    }

    /// <https://www.w3.org/TR/clipboard-apis/#clipboard-actions>
    pub(crate) fn handle_clipboard_action(
        &self,
        cx: &mut JSContext,
        editing_context: &EditingContext,
        action: ClipboardAction,
    ) -> InputEventResult {
        let clipboard_event_type = match action {
            ClipboardAction::Copy => ClipboardEventType::Copy,
            ClipboardAction::Cut => ClipboardEventType::Cut,
            ClipboardAction::Paste | ClipboardAction::PastePlain => ClipboardEventType::Paste,
        };

        // The script_triggered flag is set if the action runs because of a script, e.g. document.execCommand()
        let script_triggered = false;

        // The script_may_access_clipboard flag is set
        // if action is paste and the script thread is allowed to read from clipboard or
        // if action is copy or cut and the script thread is allowed to modify the clipboard
        let script_may_access_clipboard = false;

        // Step 1. If the script-triggered flag is set and the script-may-access-clipboard flag is unset
        if script_triggered && !script_may_access_clipboard {
            return InputEventResult::empty();
        }

        // Step 2. Fire a clipboard event
        let event_target = editing_context.event_target();
        let is_plain = action == ClipboardAction::PastePlain;
        let clipboard_event =
            self.fire_clipboard_event(cx, &event_target, clipboard_event_type, is_plain);

        let event = clipboard_event.upcast::<Event>();
        if !event.DefaultPrevented() {
            // Step 3. If the event was not canceled, then
            match clipboard_event.clipboard_event_type() {
                ClipboardEventType::Copy if editing_context.copying_enabled() => {
                    // Step 3.1. Copy the selected contents, if any, to the clipboard.
                    // Implementations should create alternate text/html and text/plain
                    // clipboard formats when content in a web page is selected.
                    if let Some(selection) = editing_context.selection_content(cx) {
                        let html = editing_context.selection_as_html(cx, &selection);
                        self.write_to_clipboard(Some(selection), html);
                    }
                    // Step 3.2. Fire a clipboard event named clipboardchange
                    self.fire_clipboard_event(cx, &event_target, ClipboardEventType::Change, false);

                    // This is how `true` is returned from this function.
                    event.mark_as_handled();
                },
                ClipboardEventType::Cut => {
                    if let Some(selection) = editing_context.selection_content(cx) &&
                        editing_context.cutting_enabled()
                    {
                        let html = editing_context.selection_as_html(cx, &selection);
                        let canceled = editing_context.fire_cut_beforeinput_event(cx);
                        if canceled {
                            return InputEventResult::empty();
                        }

                        // Step 3.1. If there is a selection in an editable context where
                        // cutting is enabled, then
                        // Step 3.1.1. Copy the selected contents, if any, to the clipboard.
                        // Implementations should create alternate text/html and text/plain
                        // clipboard formats when content in a web page is selected.
                        self.write_to_clipboard(Some(selection), html);

                        // Step 3.1.2. Remove the contents of the selection from the document
                        // and collapse the selection.
                        editing_context.remove_the_contents_of_the_selection(cx);

                        // Step 3.1.3. Fire a clipboard event named clipboardchange
                        self.fire_clipboard_event(cx, &event_target, ClipboardEventType::Change, false);

                        // Step 3.1.4. Queue tasks to fire any events that should fire due to
                        // the modification, see §5.3 Integration with other scripts and
                        // events for details.
                        editing_context.fire_cut_events(cx);

                        // This is how `true` is returned from this function.
                        event.mark_as_handled();
                    }
                },
                ClipboardEventType::Paste => {
                    if editing_context.has_selection_or_cursor() &&
                        editing_context.pasting_enabled() &&
                        let Some(content) = self.content_to_paste(cx, &clipboard_event)
                    {
                        let canceled = editing_context.fire_paste_beforeinput_event(cx, &content);
                        if canceled {
                            return InputEventResult::empty();
                        }

                        // Step 3.1. If there is a selection or cursor in an editable context
                        // where pasting is enabled, then
                        // Step 3.1.1. Insert the most suitable content found on the
                        // clipboard, if any, into the context.
                        editing_context.insert_content(cx, &content);

                        // Step 3.1.2. Queue tasks to fire any events that should fire due to
                        // the modification, see §5.3 Integration with other scripts and
                        // events for details.
                        editing_context.fire_paste_events(cx, &content.text);

                        // This is how `true` is returned from this function.
                        event.mark_as_handled();
                    }
                },
                _ => (),
            }
        } else {
            // Step 4 If the event was canceled, then
            match clipboard_event.clipboard_event_type() {
                ClipboardEventType::Copy => {
                    // Step 4.1 Call the write content to the clipboard algorithm,
                    // passing on the DataTransferItemList items, a clear-was-called flag and a types-to-clear list.
                    if let Some(clipboard_data) = clipboard_event.clipboard_data() {
                        let drag_data_store =
                            clipboard_data.data_store().expect("This shouldn't fail");
                        self.write_content_to_the_clipboard(cx, &drag_data_store);
                    }
                },
                ClipboardEventType::Cut => {
                    // Step 4.1 Call the write content to the clipboard algorithm,
                    // passing on the DataTransferItemList items, a clear-was-called flag and a types-to-clear list.
                    if let Some(clipboard_data) = clipboard_event.clipboard_data() {
                        let drag_data_store =
                            clipboard_data.data_store().expect("This shouldn't fail");
                        self.write_content_to_the_clipboard(cx, &drag_data_store);
                    }

                    // Step 4.2 Fire a clipboard event named clipboardchange
                    self.fire_clipboard_event(cx, &event_target, ClipboardEventType::Change, false);
                },
                // Step 4.1 Return false.
                ClipboardEventType::Paste => (),
                _ => (),
            }
        }

        // Step 5: Return true from the action.
        // In this case we are returning the `InputEventResult` instead of true or false.
        event.flags().into()
    }

    /// <https://www.w3.org/TR/clipboard-apis/#fire-a-clipboard-event>
    fn fire_clipboard_event(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        clipboard_event_type: ClipboardEventType,
        is_plain: bool,
    ) -> DomRoot<ClipboardEvent> {
        let clipboard_event = ClipboardEvent::new(
            cx,
            self.window(),
            None,
            clipboard_event_type,
            EventBubbles::Bubbles,
            EventCancelable::Cancelable,
            None,
        );

        // Step 1 Let clear_was_called be false
        // Step 2 Let types_to_clear an empty list
        let mut drag_data_store = DragDataStore::new();

        // Step 4 let clipboard-entry be the sequence number of clipboard content, null if the OS doesn't support it.

        // Step 5 let trusted be true if the event is generated by the user agent, false otherwise
        let trusted = true;

        // Step 6 if the context is editable:
        // Step 6.2 else TODO require Selection see https://github.com/w3c/clipboard-apis/issues/70
        // Step 7
        match clipboard_event.clipboard_event_type() {
            ClipboardEventType::Copy | ClipboardEventType::Cut => {
                // Step 7.2.1
                drag_data_store.set_mode(Mode::ReadWrite);
            },
            ClipboardEventType::Paste => {
                let (callback, receiver) =
                    GenericCallback::new_blocking().expect("Could not create callback");
                self.send_to_embedder(EmbedderMsg::GetClipboardText(self.webview_id(), callback));
                let text_contents = receiver
                    .recv()
                    .map(Result::unwrap_or_default)
                    .unwrap_or_default();
                // Sanderling: The user can also ask for only the text.
                let files = match is_plain {
                    false => self.files_in_clipboard(),
                    true => ClipboardFiles::None,
                };

                // Step 7.1.1
                drag_data_store.set_mode(Mode::ReadOnly);
                // Step 7.1.2 If trusted or the implementation gives script-generated events access to the clipboard
                if trusted {
                    // Step 7.1.2.1 For each clipboard-part on the OS clipboard:

                    // Step 7.1.2.1.1 If clipboard-part contains plain text, then
                    // Sanderling: Pages take an empty text for a text. With files, some file
                    // managers also give their paths as a text, which are not for the page.
                    if !text_contents.is_empty() && files != ClipboardFiles::Files {
                        let data = DOMString::from(text_contents);
                        let type_ = DOMString::from_static("text/plain");
                        let _ = drag_data_store.add(Kind::Text { data, type_ });
                    }

                    // Step 7.1.2.1.3 If clipboard-part contains HTML- or XHTML-formatted text then
                    // Sanderling: Pages get it as it is, as in other browsers. What the browser
                    // itself inserts is clean, see `content_to_paste`.
                    if !is_plain &&
                        files != ClipboardFiles::Files &&
                        let Some(html) = self.html_in_clipboard()
                    {
                        let data = DOMString::from(html);
                        let type_ = DOMString::from_static("text/html");
                        let _ = drag_data_store.add(Kind::Text { data, type_ });
                    }

                    // Step 7.1.2.1.2 If clipboard-part represents file references, then for each file reference
                    // Sanderling: This and pictures, which other browsers give as a file too.
                    match files {
                        ClipboardFiles::None => {},
                        ClipboardFiles::Picture(bytes) => {
                            let _ = drag_data_store.add(Kind::File {
                                bytes,
                                name: DOMString::from_static("image.png"),
                                type_: "image/png".into(),
                            });
                        },
                        ClipboardFiles::Files => {
                            let files = self.pasted_files();
                            self.event_handler()
                                .add_files(cx, &mut drag_data_store, files);
                        },
                    }
                    // Step 7.1.3 Update clipboard-event-data’s files to match clipboard-event-data’s items
                    // Step 7.1.4 Update clipboard-event-data’s types to match clipboard-event-data’s items
                }
            },
            ClipboardEventType::Change | ClipboardEventType::Other(..) => (),
        }

        // Step 3
        let clipboard_event_data = DataTransfer::new(
            cx,
            self.window(),
            Rc::new(RefCell::new(Some(drag_data_store))),
        );

        // Step 8
        clipboard_event.set_clipboard_data(Some(&clipboard_event_data));

        // Step 9
        let event = clipboard_event.upcast::<Event>();
        event.set_trusted(trusted);

        // Step 10 Set event’s composed to true.
        event.set_composed(true);

        // Step 11
        event.dispatch(cx, target, false);

        DomRoot::from(clipboard_event)
    }

    /// Sanderling: The browser answers only if the user has just pasted into this page.
    fn files_in_clipboard(&self) -> ClipboardFiles {
        let (callback, receiver) =
            GenericCallback::new_blocking().expect("Could not create callback");
        self.send_to_embedder(EmbedderMsg::GetClipboardFiles(self.webview_id(), callback));
        receiver.recv().unwrap_or_default()
    }

    /// Sanderling: The browser answers only once after the user has pasted into this page.
    fn html_in_clipboard(&self) -> Option<String> {
        let (callback, receiver) =
            GenericCallback::new_blocking().expect("Could not create callback");
        self.send_to_embedder(EmbedderMsg::GetClipboardHtml(self.webview_id(), callback));
        let html = receiver.recv().ok()?.ok()?;
        (!html.is_empty()).then_some(html)
    }

    /// Sanderling: What the browser inserts itself if the page does not handle a paste. Returns
    /// `None` if there is nothing.
    fn content_to_paste(&self, cx: &mut JSContext, event: &ClipboardEvent) -> Option<Content> {
        let text = event.content("text/plain").unwrap_or_default();
        // The outermost editable element decides, if there is nothing between that is not editable.
        let mut host = self.selected_editing_host();
        while let Some(outer) = (host.as_ref())
            .and_then(|host| host.GetParentNode())
            .and_then(|parent| parent.editing_host_of())
        {
            host = Some(outer);
        }
        let takes_formats = host.as_ref().is_some_and(|host| {
            !host
                .downcast::<HTMLElement>()
                .is_some_and(|host| host.ContentEditable().str() == "plaintext-only")
        });
        let html = event
            .content("text/html")
            .filter(|_| host.is_some())
            .map(|html| clean_html_to_paste(cx, self.window(), html))
            .filter(|html| !html.trim().is_empty());
        (!text.is_empty() || html.is_some() && takes_formats).then_some(Content {
            text,
            html,
            takes_formats,
        })
    }

    /// Sanderling: Writes what the user copies.
    fn write_to_clipboard(&self, text: Option<String>, html: Option<String>) {
        let webview = self.webview_id();
        let contents = ClipboardContents {
            text,
            html,
            picture: None,
        };
        if contents.html.is_some() && contents.is_fine() {
            let (callback, _) = GenericCallback::new_blocking().expect("Could not create callback");
            self.send_to_embedder(EmbedderMsg::BeginClipboardWrite(webview));
            self.send_to_embedder(EmbedderMsg::SetClipboard(webview, contents, callback));
        } else if let Some(text) = contents.text {
            self.send_to_embedder(EmbedderMsg::SetClipboardText(webview, text));
        }
    }

    /// Sanderling: The files after [`ClipboardFiles::Files`]. Their content stays where it is until
    /// the page reads it.
    fn pasted_files(&self) -> Vec<SelectedFile> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let callback = profile_traits::generic_callback::GenericCallback::new(move |response| {
            let _ = sender.send(response);
        })
        .expect("Could not create callback");
        let request = FilePickerRequest {
            origin: self.window().origin().immutable().clone(),
            current_paths: Vec::new(),
            filter_patterns: Vec::new(),
            allow_select_multiple: true,
            accept_current_paths_for_testing: false,
            select_directory: false,
            is_drop: false,
            is_paste: true,
        };
        let message = FileManagerThreadMsg::SelectFiles(
            self.embedder_controls().next_control_id(),
            request,
            callback,
        );
        let sent = self
            .window()
            .as_global_scope()
            .resource_threads()
            .sender()
            .send(CoreResourceMsg::ToFileManager(message));
        match sent.ok().and_then(|()| receiver.recv().ok()) {
            Some(Ok(EmbedderControlResponse::FilePicker(Some(files)))) => files,
            _ => Vec::new(),
        }
    }

    /// <https://www.w3.org/TR/clipboard-apis/#write-content-to-the-clipboard>
    fn write_content_to_the_clipboard(&self, cx: &mut JSContext, drag_data_store: &DragDataStore) {
        // Step 1
        if drag_data_store.list_len() > 0 {
            // Step 1.1 Clear the clipboard.
            // Sanderling: New contents replace the old ones anyway. On Linux, a text could get lost
            // when it came right after that.
            // Step 1.2
            // Sanderling: Text and HTML go there together, because the last one would replace the
            // others. Editors also add their own formats, which no other program knows.
            let item = |wanted: &str| {
                let mut items = drag_data_store.iter_item_list();
                items.find_map(|item| match item {
                    Kind::Text { data, type_ } if *type_ == wanted => Some(data.to_string()),
                    _ => None,
                })
            };
            let text = item("text/plain");
            let html = item("text/html")
                .filter(|html| html.len() <= ClipboardContents::MOST_TEXT)
                .map(|html| clean_html(cx, self.window(), html));
            if text.is_none() && html.is_none() {
                self.send_to_embedder(EmbedderMsg::ClearClipboard(self.webview_id()));
            } else {
                self.write_to_clipboard(text, html);
            }
        } else {
            // Step 2.1
            if drag_data_store.clear_was_called {
                // Step 2.1.1 If types-to-clear list is empty, clear the clipboard
                self.send_to_embedder(EmbedderMsg::ClearClipboard(self.webview_id()));
                // Step 2.1.2 Else remove the types in the list from the clipboard
                // As of now this can't be done with Arboard, and it's possible that will be removed from the spec
            }
        }
    }

    /// Sanderling: What `beforeinput` and `input` tell about a paste. For elements with
    /// `contenteditable`, the text is in `dataTransfer`.
    fn input_for_paste(&self, cx: &mut JSContext, content: &Content) -> Input {
        self.input_with_content(cx, "insertFromPaste", &content.text, content.html.as_deref())
    }

    /// What events tell about an edit whose text is in their `dataTransfer`.
    pub(crate) fn input_with_text(
        &self,
        cx: &mut JSContext,
        input_type: &'static str,
        text: &str,
    ) -> Input {
        self.input_with_content(cx, input_type, text, None)
    }

    fn input_with_content(
        &self,
        cx: &mut JSContext,
        input_type: &'static str,
        text: &str,
        html: Option<&str>,
    ) -> Input {
        let mut store = DragDataStore::new();
        store.set_mode(Mode::ReadWrite);
        let _ = store.add(Kind::Text {
            data: DOMString::from(text),
            type_: DOMString::from_static("text/plain"),
        });
        if let Some(html) = html {
            let _ = store.add(Kind::Text {
                data: DOMString::from(html),
                type_: DOMString::from_static("text/html"),
            });
        }
        store.set_mode(Mode::ReadOnly);
        let store = Rc::new(RefCell::new(Some(store)));
        Input {
            data_transfer: Some(DataTransfer::new(cx, self.window(), store)),
            ..Input::new(input_type, None)
        }
    }

    /// Sanderling: The element that is edited with `designMode`. By the specification that is the
    /// root element, but the commands would then split the body into two.
    pub(crate) fn edited_body(&self) -> Option<DomRoot<Node>> {
        if !self.is_in_design_mode() {
            return None;
        }
        self.GetBody()
            .filter(|body| body.is_editing_host())
            .map(DomRoot::upcast)
    }

    /// Sanderling: With `designMode`, one can type without a click. The caret goes to the start of
    /// the document, unless it is in there already.
    pub(crate) fn put_caret_in_edited_document(&self, cx: &mut JSContext) {
        let Some(body) = self.edited_body() else {
            return;
        };
        let is_focus_elsewhere = self
            .focus_handler()
            .focused_area()
            .element()
            .is_some_and(|focused| {
                !focused
                    .upcast::<Node>()
                    .is_shadow_including_inclusive_ancestor_of(&body)
            });
        if is_focus_elsewhere {
            return;
        }
        let Some(selection) = self.GetSelection(cx) else {
            return;
        };
        let is_inside = selection
            .composed_focus_position()
            .is_some_and(|place| body.is_shadow_including_inclusive_ancestor_of(&place.container));
        if !is_inside {
            let _ = selection.Collapse(cx, Some(&body), 0);
        }
    }

    /// Sanderling: Whether the editable content that gets the keys takes text only, or `None` if
    /// there is none.
    fn is_focused_editing_host_plain(&self, cx: &mut JSContext) -> Option<bool> {
        self.put_caret_in_edited_document(cx);
        let host = self.selected_editing_host()?;
        // The caret can still be in there while something else has the focus, and the keys are for
        // that.
        let is_focus_elsewhere = self
            .focus_handler()
            .focused_area()
            .element()
            .is_some_and(|focused| {
                !host.is_shadow_including_inclusive_ancestor_of(focused.upcast())
            });
        (!is_focus_elsewhere).then(|| {
            host.downcast::<HTMLElement>()
                .is_some_and(|host| host.ContentEditable().str() == "plaintext-only")
        })
    }

    /// Sanderling: The keys for bold, italic and underlined text in editable content, unless the
    /// page has its own.
    pub(crate) fn perform_formatting_key(
        &self,
        cx: &mut JSContext,
        event: &KeyboardTypesEvent,
    ) -> bool {
        let Some(Some((command, input_type))) =
            ShortcutMatcher::new(event.state, event.key.clone(), event.modifiers)
                .shortcut(CMD_OR_CONTROL, 'B', || {
                    Some((CommandName::Bold, "formatBold"))
                })
                .shortcut(CMD_OR_CONTROL, 'I', || {
                    Some((CommandName::Italic, "formatItalic"))
                })
                .shortcut(CMD_OR_CONTROL, 'U', || {
                    Some((CommandName::Underline, "formatUnderline"))
                })
                .otherwise(|| None)
        else {
            return false;
        };
        servo_config::pref!(dom_exec_command_enabled) &&
            self.is_focused_editing_host_plain(cx) == Some(false) &&
            self.edit(
                cx,
                command,
                DOMString::new(),
                Input::new(input_type, None),
                None,
            )
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#additional-requirements>
    ///
    /// This function does not do any checks for whether or not we are actually inside an
    /// editing host, since those checks are performed by exec_command_for_command_id
    /// either way.
    pub(crate) fn perform_editing_action(
        &self,
        cx: &mut JSContext,
        editing_action: &EditingAction,
    ) -> bool {
        if !servo_config::pref!(dom_exec_command_enabled) {
            return false;
        }
        // Sanderling: What a person does, see `rich_text.rs`.
        let Some(is_plain) = self.is_focused_editing_host_plain(cx) else {
            return false;
        };

        use EditingDirection::{Backward, Forward};
        let (command, input_type, text, deletion) = match editing_action {
            EditingAction::MoveCursor(direction, motion, modify_selection) => {
                return self.move_caret(cx, *direction, *motion, *modify_selection);
            },
            EditingAction::Undo => return self.undo_or_redo(cx, false),
            EditingAction::Redo => return self.undo_or_redo(cx, true),
            EditingAction::StartComposition => {
                self.take_composition();
                return true;
            },
            EditingAction::InsertCompositionText(text) => return self.compose(cx, text, false),
            EditingAction::EndComposition(text) => return self.compose(cx, text, true),
            EditingAction::SelectAll | EditingAction::Clipboard(_) => {
                unreachable!("Should have been handled before this point.")
            },
            // > When the user instructs the user agent to insert a line break inside an
            // > editing host without breaking out of the current block, such as by
            // > pressing Shift-Enter or Option-Enter while the cursor is in an editable
            // > node, the user agent must call execCommand("insertlinebreak") on the
            // > relevant document.
            EditingAction::InsertNewline => {
                (CommandName::InsertLineBreak, "insertLineBreak", None, None)
            },
            EditingAction::InsertParagraph if is_plain => {
                (CommandName::InsertLineBreak, "insertLineBreak", None, None)
            },
            EditingAction::InsertParagraph => {
                (CommandName::InsertParagraph, "insertParagraph", None, None)
            },
            EditingAction::Backspace(motion) => (
                CommandName::Delete,
                match motion {
                    EditingMotion::Word => "deleteWordBackward",
                    EditingMotion::Line | EditingMotion::LineStartOrEnd => {
                        "deleteSoftLineBackward"
                    },
                    _ => "deleteContentBackward",
                },
                None,
                Some((Backward, *motion)),
            ),
            EditingAction::Delete => (
                CommandName::ForwardDelete,
                "deleteContentForward",
                None,
                Some((Forward, EditingMotion::Grapheme)),
            ),
            EditingAction::DeleteWordForward => (
                CommandName::ForwardDelete,
                "deleteWordForward",
                None,
                Some((Forward, EditingMotion::Word)),
            ),
            EditingAction::InsertText(text) => {
                (CommandName::InsertText, "insertText", Some(text.as_str()), None)
            },
        };
        self.edit(
            cx,
            command,
            DOMString::from(text.unwrap_or_default()),
            Input::new(input_type, text),
            deletion,
        )
    }

    fn handle_mousedown_event(
        &self,
        cx: &mut JSContext,
        mouse_event: &MouseEvent,
        hit_test_result: &HitTestResult,
    ) {
        assert_eq!(mouse_event.upcast::<Event>().type_(), atom!("mousedown"));

        let Some(selection) = self.GetSelection(cx) else {
            return;
        };

        if mouse_event.button() == MouseButton::Auxiliary {
            let _ = selection.Collapse(cx, None, 0);
            mouse_event.upcast::<Event>().mark_as_handled();
            return;
        }

        if mouse_event.button() != MouseButton::Primary {
            return;
        }

        let Some(action) = MouseButtonSelectionAction::from_mouse_event(mouse_event) else {
            return;
        };

        // When the hit test cannot find a suitable DOM position for selection, just
        // use the first offset within the target node of the `mousedown` event. This
        // is a reasonable place to start the selection from.
        let boundary = hit_test_result
            .dom_position_for_selection
            .clone()
            .unwrap_or_else(|| RootedSelectionBoundary::start_of(&hit_test_result.node));
        // Sanderling: In an editable element, a click beside or below the text belongs to the text
        // that is closest.
        let editing_host = hit_test_result.node.editing_host_of().or_else(|| {
            // With `designMode`, this is a click below a short text.
            hit_test_result
                .node
                .is::<HTMLHtmlElement>()
                .then(|| self.edited_body())?
        });
        let boundary = editing_host
            .as_ref()
            .and_then(|host| {
                let point = hit_test_result.point_in_frame.map(Au::from_f32_px);
                self.caret_place_at(cx, host, point)
            })
            .unwrap_or(boundary);
        // A click beside such an element does not go into it.
        let boundary = if boundary.container.editing_host_of() == editing_host {
            boundary
        } else {
            RootedSelectionBoundary::start_of(&hit_test_result.node)
        };
        let Some((boundary, user_select_contain_node)) =
            adjust_anchor_for_user_select(cx, boundary)
        else {
            return;
        };

        let segment_data = match action {
            MouseButtonSelectionAction::MoveCursor => {
                if mouse_event.ShiftKey() && selection.RangeCount() > 0 {
                    let _ = selection.Extend(cx, &boundary.container, boundary.offset);
                } else {
                    selection.collapse_to_dom_position(cx, &boundary);
                }
                None
            },
            MouseButtonSelectionAction::SelectRange(granularity) => self
                .window()
                .query_text_segment(
                    cx,
                    &boundary.container,
                    boundary.utf32_offset(),
                    granularity,
                )
                .map(|(start, end)| {
                    selection.set_anchor_and_focus(cx, &start, &end);
                    (granularity, start, end)
                }),
        };

        self.event_handler().install_drag_gesture(DragGesture::new(
            DragHandler::DocumentSelection(DocumentSelectionDragHandler::new(
                self,
                user_select_contain_node.as_deref(),
                segment_data.map(|(granularity, start, end)| DocumentDragSegment {
                    granularity,
                    range: SelectionRange::new_from_rooted(start, end),
                }),
            )),
        ));

        mouse_event.upcast::<Event>().mark_as_handled();
    }
}

pub(crate) enum TextControlElementEditingContext {
    TextArea(DomRoot<HTMLTextAreaElement>),
    Input(DomRoot<HTMLInputElement>),
}

impl TextControlElementEditingContext {
    pub(crate) fn text_control_element(&self) -> &dyn TextControlElement {
        match self {
            TextControlElementEditingContext::TextArea(text_area) => &**text_area,
            TextControlElementEditingContext::Input(input) => &**input,
        }
    }

    fn handle_mousedown_event(&self, mouse_event: &MouseEvent, hit_test_result: &HitTestResult) {
        let text_control = self.text_control_element();
        let selected_before = text_control.text_input().selection_state();
        if text_control.text_input_mut().handle_mousedown_event(
            text_control.as_element(),
            mouse_event,
            hit_test_result,
        ) {
            text_control.maybe_update_shared_selection();
            text_control.note_selected_by_user(selected_before);
            mouse_event.upcast::<Event>().mark_as_handled();
        }
    }
}

pub(crate) enum EditingContext {
    TextControl(TextControlElementEditingContext),
    Document(DomRoot<Document>),
}

impl TryFrom<&Node> for EditingContext {
    type Error = ();

    fn try_from(node: &Node) -> Result<Self, Self::Error> {
        if let Some(text_area) = node.downcast::<HTMLTextAreaElement>() {
            return Ok(EditingContext::TextControl(
                TextControlElementEditingContext::TextArea(DomRoot::from_ref(text_area)),
            ));
        }
        if let Some(input) = node.downcast::<HTMLInputElement>() &&
            input.is_textual_or_password()
        {
            return Ok(EditingContext::TextControl(
                TextControlElementEditingContext::Input(DomRoot::from_ref(input)),
            ));
        }
        Err(())
    }
}

impl EditingContext {
    pub(crate) fn event_target(&self) -> DomRoot<EventTarget> {
        match self {
            EditingContext::TextControl(element) => match element {
                TextControlElementEditingContext::TextArea(text_area) => {
                    DomRoot::from_ref(text_area.upcast())
                },
                TextControlElementEditingContext::Input(input) => DomRoot::from_ref(input.upcast()),
            },
            EditingContext::Document(document) => {
                document.event_handler().target_for_events_following_focus()
            },
        }
    }

    pub(crate) fn document(&self) -> DomRoot<Document> {
        match self {
            EditingContext::TextControl(element) => match element {
                TextControlElementEditingContext::TextArea(element) => element.owner_document(),
                TextControlElementEditingContext::Input(element) => element.owner_document(),
            },
            EditingContext::Document(document) => document.clone(),
        }
    }

    pub(crate) fn selection_content(&self, cx: &mut JSContext) -> Option<String> {
        match self {
            EditingContext::TextControl(element) => element
                .text_control_element()
                .text_input()
                .selection_content(),
            EditingContext::Document(document) => document
                .selection()
                .map(|selection| selection.Stringifier(cx).to_string())
                .filter(|selection| !selection.is_empty()),
        }
    }

    /// Sanderling: The selection with its formats. `text` is what it has without them.
    pub(crate) fn selection_as_html(&self, cx: &mut JSContext, text: &str) -> Option<String> {
        match self {
            EditingContext::TextControl(_) => None,
            EditingContext::Document(document) => {
                let selection = document.selection()?;
                copied_html(cx, &selection, text)
            },
        }
    }

    pub(crate) fn has_uncollapsed_selection(&self) -> bool {
        match self {
            EditingContext::TextControl(element) => {
                element.text_control_element().has_uncollapsed_selection()
            },
            EditingContext::Document(document) => document
                .selection()
                .is_some_and(|selection| !selection.collapsed()),
        }
    }

    pub(crate) fn has_selectable_text(&self) -> bool {
        match self {
            EditingContext::TextControl(element) => {
                element.text_control_element().has_selectable_text()
            },
            EditingContext::Document(..) => true,
        }
    }

    pub(crate) fn has_selection_or_cursor(&self) -> bool {
        match self {
            EditingContext::TextControl(..) => true,
            EditingContext::Document(document) => document
                .selection()
                .is_some_and(|selection| selection.RangeCount() > 0),
        }
    }

    pub(crate) fn copying_enabled(&self) -> bool {
        match self {
            EditingContext::TextControl(element) => {
                !element.text_control_element().is_password_field()
            },
            EditingContext::Document(..) => true,
        }
    }

    pub(crate) fn cutting_enabled(&self) -> bool {
        // `pasting_enabled` ensures that the editable content can be modified, which is necessary
        // for cutting text.
        self.copying_enabled() && self.pasting_enabled()
    }

    pub(crate) fn pasting_enabled(&self) -> bool {
        match self {
            EditingContext::TextControl(element) => {
                !element.text_control_element().is_read_only_or_disabled()
            },
            EditingContext::Document(document) => document.selected_editing_host().is_some(),
        }
    }

    /// Sanderling: Whether a command works in the text field that has the focus. `None` if there is
    /// none, or for commands that are not about text.
    pub(crate) fn is_enabled_in_text_control(&self, command: CommandName) -> Option<bool> {
        let EditingContext::TextControl(element) = self else {
            return None;
        };
        let element = element.text_control_element();
        match command {
            CommandName::Copy => Some(element.has_uncollapsed_selection()),
            CommandName::Cut => {
                Some(element.has_uncollapsed_selection() && !element.is_read_only_or_disabled())
            },
            CommandName::InsertText | CommandName::Delete | CommandName::ForwardDelete => {
                Some(!element.is_read_only_or_disabled())
            },
            CommandName::Undo | CommandName::Redo => Some(
                !element.is_read_only_or_disabled() &&
                    element.text_input().can_undo(command == CommandName::Redo),
            ),
            CommandName::InsertParagraph | CommandName::InsertLineBreak => Some(
                !element.is_read_only_or_disabled() &&
                    element.text_input().mode() == Lines::Multiple,
            ),
            _ => None,
        }
    }

    /// Sanderling: Changes a text field for a script. `None` if this is not one.
    pub(crate) fn edit_text_control(
        &self,
        cx: &mut JSContext,
        command: CommandName,
        text: &DOMString,
    ) -> Option<bool> {
        let EditingContext::TextControl(element) = self else {
            return None;
        };
        let element = element.text_control_element();
        if element.is_read_only_or_disabled() {
            return Some(false);
        }
        // Other browsers don't fire "beforeinput" for scripts.
        let run = |cx: &mut JSContext, action| {
            // The page may just have hidden the field.
            let node = element.as_element().upcast::<Node>();
            node.owner_window()
                .layout_reflow(cx, QueryMsg::BoxTreeQuery);
            if !node.is_being_rendered_or_delegates_rendering(None) {
                return false;
            }
            let reaction = element.text_input_mut().perform_editing_action(action);
            let has_effect = reaction != KeyReaction::Nothing;
            element.handle_key_reaction(cx, reaction);
            has_effect
        };
        match command {
            CommandName::Undo => {
                return Some(run(cx, EditingAction::Undo));
            },
            CommandName::Redo => {
                return Some(run(cx, EditingAction::Redo));
            },
            CommandName::InsertParagraph | CommandName::InsertLineBreak => {
                if element.text_input().mode() != Lines::Multiple {
                    return Some(false);
                }
                element.insert_content(cx, "\n");
                let input_type = if command == CommandName::InsertParagraph {
                    InputEventType::InsertParagraph
                } else {
                    InputEventType::InsertLineBreak
                };
                element.fire_input_event(cx, None, input_type);
                return Some(true);
            },
            _ => {},
        }
        if command == CommandName::InsertText {
            element.insert_content(cx, &text.str());
            element.fire_input_event(cx, Some(text.to_string()), InputEventType::InsertText);
            return Some(true);
        }
        let (action, input_type) = if command == CommandName::Delete {
            (
                EditingAction::Backspace(EditingMotion::Grapheme),
                InputEventType::DeleteContentBackward,
            )
        } else {
            (EditingAction::Delete, InputEventType::DeleteContentForward)
        };
        if element.has_uncollapsed_selection() {
            element.remove_the_contents_of_the_selection(cx);
            element.fire_input_event(cx, None, input_type);
            return Some(true);
        }
        Some(run(cx, action))
    }

    pub(crate) fn remove_the_contents_of_the_selection(&self, cx: &mut JSContext) {
        match self {
            EditingContext::TextControl(element) => {
                element
                    .text_control_element()
                    .remove_the_contents_of_the_selection(cx);
            },
            EditingContext::Document(document) => document.apply_prepared_edit(
                cx,
                CommandName::Delete,
                DOMString::new(),
                &Input::new("deleteByCut", None),
            ),
        }
    }

    /// Returns true if and only if the cut should be canceled.
    pub(crate) fn fire_cut_beforeinput_event(&self, cx: &mut JSContext) -> bool {
        match self {
            EditingContext::TextControl(element) => element
                .text_control_element()
                .fire_beforeinput_event(cx, None, InputEventType::DeleteByCut),
            EditingContext::Document(document) => {
                !document.prepare_edit(cx, &Input::new("deleteByCut", None))
            },
        }
    }

    /// Returns true if and only if the paste should be canceled.
    pub(crate) fn fire_paste_beforeinput_event(&self, cx: &mut JSContext, content: &Content) -> bool {
        match self {
            EditingContext::TextControl(element) => element
                .text_control_element()
                .fire_beforeinput_event(cx, Some(&content.text), InputEventType::InsertFromPaste),
            EditingContext::Document(document) => {
                let input = document.input_for_paste(cx, content);
                !document.prepare_edit(cx, &input)
            },
        }
    }

    pub(crate) fn fire_cut_events(&self, cx: &mut JSContext) {
        match self {
            EditingContext::TextControl(element) => {
                element
                    .text_control_element()
                    .fire_input_event(cx, None, InputEventType::DeleteByCut);
            },
            EditingContext::Document(..) => {},
        }
    }

    pub(crate) fn insert_content(&self, cx: &mut JSContext, content: &Content) {
        match self {
            EditingContext::TextControl(element) => {
                element
                    .text_control_element()
                    .insert_content(cx, &content.text);
            },
            EditingContext::Document(document) => {
                let input = document.input_for_paste(cx, content);
                if content.takes_formats &&
                    let Some(html) = &content.html &&
                    let Some(selection) = document.selection() &&
                    can_paste_html(cx, &selection)
                {
                    let html = DOMString::from(&**html);
                    return document.apply_prepared_edit(cx, CommandName::InsertHtml, html, &input);
                }
                let text = content.text.replace("\r\n", "\n").replace('\r', "\n");
                document.apply_prepared_edit(
                    cx,
                    CommandName::InsertText,
                    DOMString::from(text),
                    &input,
                );
            },
        }
    }

    pub(crate) fn fire_paste_events(&self, cx: &mut JSContext, text_content: &str) {
        match self {
            EditingContext::TextControl(element) => {
                element.text_control_element().fire_input_event(
                    cx,
                    Some(text_content.to_owned()),
                    InputEventType::InsertFromPaste,
                );
            },
            EditingContext::Document(..) => {},
        }
    }

    pub(crate) fn select_all(&self, cx: &mut JSContext) {
        match self {
            EditingContext::TextControl(element) => {
                let text_control = element.text_control_element();
                let selected_before = text_control.text_input().selection_state();
                text_control.select_all();
                text_control.note_selected_by_user(selected_before);
            },
            EditingContext::Document(document) => {
                let Some(selection) = document.GetSelection(cx) else {
                    return;
                };
                // Sanderling: In an editable element, only what is in there.
                if let Some(node) = document
                    .selected_editing_host()
                    .or_else(|| document.GetBody().map(DomRoot::upcast::<Node>))
                    .or_else(|| document.GetDocumentElement().map(DomRoot::upcast::<Node>))
                {
                    let _ = selection.SelectAllChildren(cx, &node);
                }
            },
        }
    }

    pub(crate) fn perform_editing_action(&self, cx: &mut JSContext, action: EditingAction) -> bool {
        if let Some(node) = self.event_target().downcast::<Node>() {
            // A previous event listener, such as keydown or beforeinput, might have
            // hidden the event target. So we should re-check the layout and see if
            // the node is still being rendered before performing an editing action
            // on it.
            // Sanderling: `is_being_rendered_or_delegates_rendering` inspects layout boxes.
            node.owner_window().layout_reflow(cx, QueryMsg::BoxTreeQuery);
            if !node.is_being_rendered_or_delegates_rendering(None) {
                return false;
            }
        }

        // A couple editing actions can be performed via the external interface of
        // `EditingContext`. If that's the case we want to do that so that the same
        // code path is used regardless of how the action was executed.
        if let EditingAction::Clipboard(clipboard_action) = action {
            return self
                .document()
                .handle_clipboard_action(cx, self, clipboard_action)
                .contains(InputEventResult::Consumed);
        }

        if let EditingAction::SelectAll = action {
            self.select_all(cx);
            return true;
        }

        match self {
            EditingContext::TextControl(element) => element
                .text_control_element()
                .perform_editing_action(cx, action),
            EditingContext::Document(document) => document.perform_editing_action(cx, &action),
        }
    }

    pub(crate) fn handle_mousedown_event(
        &self,
        cx: &mut JSContext,
        mouse_event: &MouseEvent,
        hit_test_result: &HitTestResult,
    ) {
        match self {
            EditingContext::TextControl(element) => {
                element.handle_mousedown_event(mouse_event, hit_test_result)
            },
            EditingContext::Document(document) => {
                document.handle_mousedown_event(cx, mouse_event, hit_test_result)
            },
        }
    }
}

pub(crate) fn editing_action_from_keyboard_event(
    event: &KeyboardTypesEvent,
) -> Option<EditingAction> {
    let mut modifiers = event.modifiers;
    if let Some(action) = ShortcutMatcher::new(event.state, event.key.clone(), modifiers)
        .shortcut(CMD_OR_CONTROL, 'A', || Some(EditingAction::SelectAll))
        .shortcut(CMD_OR_CONTROL, 'C', || {
            Some(EditingAction::Clipboard(ClipboardAction::Copy))
        })
        .shortcut(CMD_OR_CONTROL, 'X', || {
            Some(EditingAction::Clipboard(ClipboardAction::Cut))
        })
        .shortcut(CMD_OR_CONTROL, 'V', || {
            Some(EditingAction::Clipboard(ClipboardAction::Paste))
        })
        .shortcut(CMD_OR_CONTROL | Modifiers::SHIFT, 'V', || {
            Some(EditingAction::Clipboard(ClipboardAction::PastePlain))
        })
        .shortcut(CMD_OR_CONTROL, 'Z', || Some(EditingAction::Undo))
        .shortcut(CMD_OR_CONTROL | Modifiers::SHIFT, 'Z', || {
            Some(EditingAction::Redo)
        })
        .optional_shortcut(cfg!(not(target_os = "macos")), CMD_OR_CONTROL, 'Y', || {
            Some(EditingAction::Redo)
        })
        // TODO: Figure out if the bit about Option+Enter works and whether or not this
        //       ends up providing the correct behavior on Mac. (i.e. whether or not
        //       Shift should be accepted in addition to Option.)
        .shortcut(Modifiers::SHIFT, Key::Named(NamedKey::Enter), || {
            Some(EditingAction::InsertNewline)
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::Enter), || {
            Some(EditingAction::InsertParagraph)
        })
        .otherwise(|| None)
        .flatten()
    {
        return Some(action);
    };

    let update_selection = if modifiers.contains(Modifiers::SHIFT) {
        ModifySelection::Yes
    } else {
        ModifySelection::No
    };
    modifiers.remove(Modifiers::SHIFT);

    ShortcutMatcher::new(KeyState::Down, event.key.clone(), modifiers)
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::ArrowLeft), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::Grapheme,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::ArrowRight), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::Grapheme,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::ArrowUp), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::Line,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::ArrowDown), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::Line,
                update_selection,
            ))
        })
        .shortcut(Modifiers::CONTROL | Modifiers::ALT, 'B', || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::Word,
                update_selection,
            ))
        })
        .shortcut(ALT_OR_CONTROL, Key::Named(NamedKey::ArrowLeft), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::Word,
                update_selection,
            ))
        })
        .shortcut(Modifiers::CONTROL | Modifiers::ALT, 'F', || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::Word,
                update_selection,
            ))
        })
        .shortcut(ALT_OR_CONTROL, Key::Named(NamedKey::ArrowRight), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::Word,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::Home), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::LineStartOrEnd,
                update_selection,
            ))
        })
        .optional_shortcut(cfg!(target_os = "macos"), Modifiers::CONTROL, 'A', || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::LineStartOrEnd,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::End), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::LineStartOrEnd,
                update_selection,
            ))
        })
        .optional_shortcut(cfg!(target_os = "macos"), Modifiers::CONTROL, 'E', || {
            Some(EditingAction::MoveCursor(
                // Changed for Sanderling: Servo went to the start.
                EditingDirection::Forward,
                EditingMotion::LineStartOrEnd,
                update_selection,
            ))
        })
        .optional_shortcut(
            cfg!(target_os = "macos"),
            Modifiers::META,
            Key::Named(NamedKey::ArrowLeft),
            || {
                Some(EditingAction::MoveCursor(
                    EditingDirection::Backward,
                    EditingMotion::LineStartOrEnd,
                    update_selection,
                ))
            },
        )
        .optional_shortcut(
            cfg!(target_os = "macos"),
            Modifiers::META,
            Key::Named(NamedKey::ArrowRight),
            || {
                Some(EditingAction::MoveCursor(
                    EditingDirection::Forward,
                    EditingMotion::LineStartOrEnd,
                    update_selection,
                ))
            },
        )
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::PageUp), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::Page,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::PageDown), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::Page,
                update_selection,
            ))
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::Delete), || {
            Some(EditingAction::Delete)
        })
        .shortcut(Modifiers::empty(), Key::Named(NamedKey::Backspace), || {
            Some(EditingAction::Backspace(EditingMotion::Grapheme))
        })
        .shortcut(ALT_OR_CONTROL, Key::Named(NamedKey::Delete), || {
            Some(EditingAction::DeleteWordForward)
        })
        .shortcut(CMD_OR_CONTROL, Key::Named(NamedKey::Home), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Backward,
                EditingMotion::DocumentStartOrEnd,
                update_selection,
            ))
        })
        .shortcut(CMD_OR_CONTROL, Key::Named(NamedKey::End), || {
            Some(EditingAction::MoveCursor(
                EditingDirection::Forward,
                EditingMotion::DocumentStartOrEnd,
                update_selection,
            ))
        })
        // Added for Sanderling: the keys for this on a Mac, whose keyboards often have no Home.
        .optional_shortcut(
            cfg!(target_os = "macos"),
            Modifiers::META,
            Key::Named(NamedKey::ArrowUp),
            || {
                Some(EditingAction::MoveCursor(
                    EditingDirection::Backward,
                    EditingMotion::DocumentStartOrEnd,
                    update_selection,
                ))
            },
        )
        .optional_shortcut(
            cfg!(target_os = "macos"),
            Modifiers::META,
            Key::Named(NamedKey::ArrowDown),
            || {
                Some(EditingAction::MoveCursor(
                    EditingDirection::Forward,
                    EditingMotion::DocumentStartOrEnd,
                    update_selection,
                ))
            },
        )
        .shortcut(ALT_OR_CONTROL, Key::Named(NamedKey::Backspace), || {
            Some(EditingAction::Backspace(EditingMotion::Word))
        })
        .optional_shortcut(
            cfg!(target_os = "macos"),
            Modifiers::META,
            Key::Named(NamedKey::Backspace),
            || Some(EditingAction::Backspace(EditingMotion::Line)),
        )
        .otherwise(|| match &event.key {
            Key::Character(character) if modifiers.is_empty() => {
                Some(EditingAction::InsertText(character.to_string()))
            },
            // Added for Sanderling: on a Mac, Option is part of how the keyboard makes characters.
            // On a Spanish or Latin American one, @ is Option+Q, and other symbols need it too.
            // Windows and Linux take AltGr off the modifiers their own way, so there only these
            // two kinds type.
            Key::Character(character)
                if cfg!(target_os = "macos") && modifiers == Modifiers::ALT =>
            {
                Some(EditingAction::InsertText(character.to_string()))
            },
            _ => None,
        })
        .flatten()
}

pub(crate) fn editing_action_from_composition_event(event: &CompositionEvent) -> EditingAction {
    match event.state {
        CompositionState::Start => EditingAction::StartComposition,
        CompositionState::Update => EditingAction::InsertCompositionText(event.data.to_string()),
        CompositionState::End => EditingAction::EndComposition(event.data.to_string()),
    }
}
