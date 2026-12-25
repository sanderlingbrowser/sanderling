/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: undo and redo in elements with `contenteditable`. While a command runs, each change
//! to the document is noted where `MutationObserver`s hear of it. Undoing makes the opposite
//! changes from the last to the first, and those are noted in turn, for redo.
//!
//! Editors written in JavaScript mostly prevent the key and have a history of their own.

use html5ever::{LocalName, Namespace, ns};
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::CharacterDataBinding::CharacterDataMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::inheritance::Castable;
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;

use crate::dom::Document;
use crate::dom::characterdata::CharacterData;
use crate::dom::element::Element;
use crate::dom::mutationobserver::Mutation;
use crate::dom::node::Node;
use crate::dom::rich_text::Input;
use crate::dom::selection::Selection;
use crate::dom::selection_range::RootedSelectionBoundary;

/// The history keeps what was removed from the page in memory.
const MOST_STEPS: usize = 200;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Change {
    Text {
        node: Dom<Node>,
        old_text: String,
    },
    Children {
        parent: Dom<Node>,
        added: Vec<Dom<Node>>,
        removed: Vec<Dom<Node>>,
        next: Option<Dom<Node>>,
    },
    Attribute {
        element: Dom<Element>,
        #[no_trace]
        name: LocalName,
        #[no_trace]
        namespace: Namespace,
        old_value: Option<String>,
    },
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct SavedSelection {
    anchor: Dom<Node>,
    anchor_offset: u32,
    focus: Dom<Node>,
    focus_offset: u32,
}

impl SavedSelection {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new(selection: &Selection) -> Option<Self> {
        let anchor = selection.composed_anchor_position()?;
        let focus = selection.composed_focus_position()?;
        Some(Self {
            anchor: Dom::from_ref(&*anchor.container),
            anchor_offset: anchor.offset,
            focus: Dom::from_ref(&*focus.container),
            focus_offset: focus.offset,
        })
    }

    fn is_caret(&self) -> bool {
        self.anchor == self.focus && self.anchor_offset == self.focus_offset
    }

    fn places(&self) -> [RootedSelectionBoundary; 2] {
        [
            (&self.anchor, self.anchor_offset),
            (&self.focus, self.focus_offset),
        ]
        .map(|(node, offset)| {
            RootedSelectionBoundary::new_with_utf16_offset(
                node.as_rooted(),
                offset.min(node.len()),
            )
        })
    }
}

/// What is taken back at once.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Step {
    host: Dom<Node>,
    changes: Vec<Change>,
    selection_before: Option<SavedSelection>,
    selection_after: Option<SavedSelection>,
    is_typing: bool,
}

#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct EditHistory {
    undo: Vec<Step>,
    redo: Vec<Step>,
    current: Option<Step>,
}

/// Whether one character after the other is one step.
pub(crate) fn is_typing(input_type: &str) -> bool {
    matches!(input_type, "insertText" | "insertCompositionText")
}

impl EditHistory {
    pub(crate) fn is_recording(&self) -> bool {
        self.current.is_some()
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn note(&mut self, target: &Node, mutation: &Mutation<'_>) {
        let Some(step) = &mut self.current else {
            return;
        };
        let nodes = |nodes: &Option<&[&Node]>| {
            nodes
                .unwrap_or_default()
                .iter()
                .map(|node| Dom::from_ref(*node))
                .collect()
        };
        let change = match mutation {
            Mutation::CharacterData { old_value } => {
                // Only the text before the first of several changes in a row matters.
                if matches!(step.changes.last(), Some(Change::Text { node, .. }) if **node == *target)
                {
                    return;
                }
                Change::Text {
                    node: Dom::from_ref(target),
                    old_text: old_value.to_string(),
                }
            },
            Mutation::ChildList {
                added,
                removed,
                next,
                ..
            } => Change::Children {
                parent: Dom::from_ref(target),
                added: nodes(added),
                removed: nodes(removed),
                next: next.map(Dom::from_ref),
            },
            Mutation::Attribute {
                name,
                namespace,
                old_value,
            } => {
                let Some(element) = target.downcast::<Element>() else {
                    return;
                };
                Change::Attribute {
                    element: Dom::from_ref(element),
                    name: name.clone(),
                    namespace: namespace.clone(),
                    old_value: old_value.map(|value| value.to_string()),
                }
            },
        };
        step.changes.push(change);
    }
}

impl Change {
    /// Returns false if the page has changed the document so that this cannot be done.
    fn take_back(&self, cx: &mut JSContext, host: &Node) -> bool {
        match self {
            Self::Text { node, old_text } => {
                let Some(text) = node.downcast::<CharacterData>() else {
                    return false;
                };
                text.SetData(cx, DOMString::from(old_text.as_str()));
                true
            },
            Self::Children {
                parent,
                added,
                removed,
                next,
            } => {
                let next = next.as_ref().map(|next| next.as_rooted());
                if next
                    .as_ref()
                    .is_some_and(|next| next.GetParentNode().as_deref() != Some(&**parent)) ||
                    removed.iter().any(|node| {
                        node.GetParentNode().is_some() || node.is_inclusive_ancestor_of(host)
                    })
                {
                    return false;
                }
                for node in added {
                    if node.GetParentNode().as_deref() != Some(&**parent) ||
                        parent.RemoveChild(cx, node).is_err()
                    {
                        return false;
                    }
                }
                removed
                    .iter()
                    .all(|node| parent.InsertBefore(cx, node, next.as_deref()).is_ok())
            },
            Self::Attribute {
                element,
                name,
                namespace,
                old_value,
            } => {
                match old_value {
                    Some(value) if *namespace == ns!() => {
                        element.set_string_attribute(cx, name, DOMString::from(value.as_str()));
                    },
                    Some(_) => return false,
                    None => {
                        element.remove_attribute(cx, namespace, name);
                    },
                }
                true
            },
        }
    }
}

impl Document {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn start_recording_edit(&self, host: &Node, selection: &Selection) {
        self.edit_history().borrow_mut().current = Some(Step {
            host: Dom::from_ref(host),
            changes: Vec::new(),
            selection_before: SavedSelection::new(selection),
            selection_after: None,
            is_typing: false,
        });
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn take_recorded_edit(&self, selection: &Selection) -> Option<Step> {
        let mut step = self.edit_history().borrow_mut().current.take()?;
        if step.changes.is_empty() {
            return None;
        }
        step.selection_after = SavedSelection::new(selection);
        Some(step)
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn stop_recording_edit(
        &self,
        selection: &Selection,
        is_typing: bool,
    ) {
        let Some(mut step) = self.take_recorded_edit(selection) else {
            return;
        };
        step.is_typing = is_typing;
        let mut history = self.edit_history().borrow_mut();
        history.redo.clear();

        // Typing goes on where it was. A new word is a new step.
        if let Some(last) = history.undo.last_mut() &&
            is_typing &&
            last.is_typing &&
            last.host == step.host &&
            !step.starts_word() &&
            let (Some(before), Some(after)) = (&step.selection_before, &last.selection_after) &&
            before.is_caret() &&
            before.focus == after.focus &&
            before.focus_offset == after.focus_offset
        {
            let mut changes = std::mem::take(&mut step.changes);
            if let (Some(Change::Text { node: old, .. }), Some(Change::Text { node: new, .. })) =
                (last.changes.last(), changes.first()) &&
                old == new
            {
                changes.remove(0);
            }
            last.changes.append(&mut changes);
            last.selection_after = step.selection_after;
            return;
        }
        history.undo.push(step);
        if history.undo.len() > MOST_STEPS {
            history.undo.remove(0);
        }
    }

    pub(crate) fn can_undo_edit(&self) -> bool {
        !self.edit_history().borrow().undo.is_empty()
    }

    pub(crate) fn can_redo_edit(&self) -> bool {
        !self.edit_history().borrow().redo.is_empty()
    }

    /// Takes back the last edit, or makes it again. Returns false outside of editable content.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn undo_or_redo(&self, cx: &mut JSContext, is_redo: bool) -> bool {
        let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) else {
            return false;
        };
        let has_step = |document: &Document| {
            let history = document.edit_history().borrow();
            let steps = if is_redo { &history.redo } else { &history.undo };
            steps.last().is_some_and(|step| *step.host == *host)
        };
        if !has_step(self) {
            return true;
        }
        let input = Input::new(if is_redo { "historyRedo" } else { "historyUndo" }, None);
        if !self.fire_input_event_before(cx, &host, &input) || !has_step(self) {
            return true;
        }

        let step = {
            let mut history = self.edit_history().borrow_mut();
            if is_redo {
                history.redo.pop()
            } else {
                history.undo.pop()
            }
        };
        let Some(step) = step else {
            return true;
        };
        // Taking back removes nodes from the page, which must stay alive meanwhile.
        let _nodes: Vec<DomRoot<Node>> = step.nodes();
        self.start_recording_edit(&host, &selection);
        let is_done = step
            .changes
            .iter()
            .rev()
            .all(|change| change.take_back(cx, &host));
        if is_done && let Some(saved) = &step.selection_before {
            let [anchor, focus] = saved.places();
            if host.is_inclusive_ancestor_of(&anchor.container) &&
                host.is_inclusive_ancestor_of(&focus.container)
            {
                selection.set_anchor_and_focus(cx, &anchor, &focus);
            }
        }
        let mut opposite = self.take_recorded_edit(&selection);
        if let Some(opposite) = &mut opposite {
            // After a redo the caret is where the edit had left it.
            opposite.selection_before = step.selection_after;
        }
        {
            let mut history = self.edit_history().borrow_mut();
            if !is_done {
                history.undo.clear();
                history.redo.clear();
            } else if is_redo {
                history.undo.extend(opposite);
            } else {
                history.redo.extend(opposite);
            }
        }
        self.fire_input_event_after(cx, &host, &input);
        self.scroll_to_caret(cx, &selection);
        true
    }
}

impl Step {
    fn starts_word(&self) -> bool {
        self.selection_after.as_ref().is_some_and(|selection| {
            selection
                .focus
                .downcast::<CharacterData>()
                .is_some_and(|text| {
                    let end = selection.focus_offset as usize;
                    let text: Vec<u16> = text.data().encode_utf16().take(end).collect();
                    let is_space = |unit: Option<&u16>| {
                        matches!(unit, None | Some(&0x20) | Some(&0xa0) | Some(&0x0a))
                    };
                    is_space(text.iter().rev().nth(1)) && !is_space(text.last())
                })
        })
    }

    fn nodes(&self) -> Vec<DomRoot<Node>> {
        let mut nodes = vec![self.host.as_rooted()];
        for change in &self.changes {
            match change {
                Change::Text { node, .. } => nodes.push(node.as_rooted()),
                Change::Children {
                    parent,
                    added,
                    removed,
                    next,
                } => {
                    nodes.push(parent.as_rooted());
                    nodes.extend(
                        added
                            .iter()
                            .chain(removed)
                            .chain(next)
                            .map(|node| node.as_rooted()),
                    );
                },
                Change::Attribute { element, .. } => {
                    nodes.push(DomRoot::from_ref(element.upcast()))
                },
            }
        }
        for selection in [&self.selection_before, &self.selection_after]
            .into_iter()
            .flatten()
        {
            nodes.push(selection.anchor.as_rooted());
            nodes.push(selection.focus.as_rooted());
        }
        nodes
    }
}
