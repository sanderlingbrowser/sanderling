/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! New for Sanderling: undo in text fields. Servo has none. Notes each change that a person makes
//! to the text. What is typed is taken back word by word, as in other browsers. When a script puts
//! another text into the field, the steps no longer fit and are forgotten.
//!
//! All places are offsets in the UTF-8 text.

use malloc_size_of_derive::MallocSizeOf;

/// Older steps are forgotten when there are more, or when they hold more text.
const MAX_STEPS: usize = 1000;
const MAX_BYTES: usize = 8 << 20;

#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub(crate) struct Step {
    pub(crate) start: u32,
    pub(crate) removed: String,
    pub(crate) inserted: String,
    /// What was selected before the change: the start and the end.
    pub(crate) selected: (u32, u32),
    /// Whether an input method is still changing the text that was inserted.
    composes: bool,
}

impl Step {
    fn size(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }

    fn inserted_end(&self) -> u32 {
        self.start + self.inserted.len() as u32
    }

    /// Takes the next change into this step, or gives it back.
    fn join(&mut self, next: Step) -> Option<Step> {
        if self.composes &&
            next.start == self.start &&
            next.removed == self.inserted
        {
            self.inserted = next.inserted;
            return None;
        }
        let is_short = |text: &str| text.chars().count() == 1 && text != "\n";
        // Typing. A new word is a new step.
        if self.removed.is_empty() &&
            next.removed.is_empty() &&
            !next.composes &&
            next.start == self.inserted_end() &&
            is_short(&next.inserted) &&
            !self.inserted.ends_with('\n') &&
            (!self.inserted.ends_with(char::is_whitespace) ||
                next.inserted.starts_with(char::is_whitespace))
        {
            self.inserted.push_str(&next.inserted);
            return None;
        }
        // Backspace and Delete, when they are pressed several times.
        if self.inserted.is_empty() && next.inserted.is_empty() && is_short(&next.removed) {
            if next.start + next.removed.len() as u32 == self.start &&
                self.selected.0 == self.selected.1
            {
                self.removed.insert_str(0, &next.removed);
                self.start = next.start;
                return None;
            }
            if next.start == self.start && self.selected == (self.start, self.start) {
                self.removed.push_str(&next.removed);
                return None;
            }
        }
        Some(next)
    }
}

#[derive(Default, MallocSizeOf)]
pub(crate) struct TextHistory {
    undo: Vec<Step>,
    redo: Vec<Step>,
    bytes: usize,
    /// Where the caret was before a key that first selects what it deletes.
    pub(crate) caret_before: Option<u32>,
}

impl TextHistory {
    pub(crate) fn note(
        &mut self,
        start: u32,
        removed: String,
        inserted: String,
        composes: bool,
    ) {
        let caret_before = self.caret_before.take();
        if removed.is_empty() && inserted.is_empty() {
            return;
        }
        self.redo.clear();
        let selected = match caret_before {
            Some(caret) => (caret, caret),
            None => (start, start + removed.len() as u32),
        };
        let next = Step {
            start,
            removed,
            inserted,
            selected,
            composes,
        };
        let next = match self.undo.last_mut() {
            Some(last) => {
                let size = last.size();
                let next = last.join(next);
                self.bytes = self.bytes + last.size() - size;
                // An input method that was given up.
                if last.size() == 0 {
                    self.undo.pop();
                }
                next
            },
            None => Some(next),
        };
        if let Some(next) = next {
            self.bytes += next.size();
            self.undo.push(next);
        }
        let mut forgotten = 0;
        while self.undo.len() - forgotten > MAX_STEPS ||
            (self.bytes > MAX_BYTES && self.undo.len() - forgotten > 1)
        {
            self.bytes -= self.undo[forgotten].size();
            forgotten += 1;
        }
        self.undo.drain(..forgotten);
    }

    /// The input method is done with its text.
    pub(crate) fn end_composition(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.composes = false;
        }
    }

    pub(crate) fn can(&self, is_redo: bool) -> bool {
        !if is_redo { &self.redo } else { &self.undo }.is_empty()
    }

    /// The step to take back or to make again. It counts as done then.
    pub(crate) fn take(&mut self, is_redo: bool) -> Option<Step> {
        let step = if is_redo {
            let step = self.redo.pop()?;
            self.bytes += step.size();
            self.undo.push(step.clone());
            step
        } else {
            let mut step = self.undo.pop()?;
            step.composes = false;
            self.bytes -= step.size();
            self.redo.push(step.clone());
            step
        };
        Some(step)
    }
}
