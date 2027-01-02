//! One line of text that can be edited, such as the address bar. Drawing it is not done here.

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

const UNDO_LIMIT: usize = 100;

#[derive(Clone, Default)]
pub struct TextField {
    text: String,
    /// Where typing goes, and the other end of the selection. Both are byte positions.
    cursor: usize,
    anchor: usize,
    /// What an input method is still composing, which is not in the text yet.
    composing: String,
    /// Whether what is selected was not typed, but added by `complete`.
    is_completed: bool,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// Whether the last change was typing, which is undone in one go.
    is_typing: bool,
    /// Whether it is for a password, which must not show or be copied.
    is_secret: bool,
    /// The word that `select_word` has selected last.
    word: Range<usize>,
}

#[derive(Clone, Copy)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

impl TextField {
    pub fn secret() -> Self {
        Self {
            is_secret: true,
            ..Self::default()
        }
    }

    /// The same with a dot for each character of a password, for showing it.
    pub fn shown(&self) -> Cow<'_, Self> {
        const DOT: char = '•';
        if !self.is_secret {
            return Cow::Borrowed(self);
        }
        let dots = |end: usize| self.text[..end].chars().count() * DOT.len_utf8();
        Cow::Owned(Self {
            text: self.text.chars().map(|_| DOT).collect(),
            cursor: dots(self.cursor),
            anchor: dots(self.anchor),
            ..Self::default()
        })
    }

    /// The position in the text for one in what `shown` returns.
    pub fn position_of_shown(&self, position: usize) -> usize {
        if !self.is_secret {
            return position;
        }
        let count = position / '•'.len_utf8();
        let place = self.text.char_indices().nth(count);
        place.map_or(self.text.len(), |(start, _)| start)
    }

    /// Replaces everything, and forgets the changes.
    pub fn set(&mut self, text: &str) {
        *self = Self {
            text: one_line(text),
            ..Self::default()
        };
        self.cursor = self.text.len();
        self.anchor = self.cursor;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn composing(&self) -> &str {
        &self.composing
    }

    /// What the user has typed, without what `complete` has added.
    pub fn typed(&self) -> &str {
        match self.is_completed {
            true => &self.text[..self.selection().start],
            false => &self.text,
        }
    }

    /// Adds what the user most likely wants to type next, selected, so that typing goes on over
    /// it.
    pub fn complete(&mut self, rest: &str) {
        self.drop_completion();
        if !rest.is_empty() {
            self.cursor = self.text.len();
            self.text.push_str(&one_line(rest));
            self.anchor = self.text.len();
            self.is_completed = true;
        }
    }

    /// Takes away what `complete` has added, unless the user has accepted it. Returns whether
    /// there was something.
    pub fn drop_completion(&mut self) -> bool {
        let was_completed = std::mem::take(&mut self.is_completed);
        if was_completed {
            self.text.truncate(self.selection().start);
            self.cursor = self.text.len();
            self.anchor = self.cursor;
        }
        was_completed
    }

    pub fn compose(&mut self, text: &str) {
        if !text.is_empty() {
            self.drop_completion();
        }
        self.composing = one_line(text);
    }

    /// From where to where the text on the screen is selected, with the cursor at the second.
    pub fn selected_from_to(&self) -> (usize, usize) {
        if !self.is_secret {
            return (self.anchor, self.cursor);
        }
        let shown = |position: usize| self.text[..position].chars().count() * '•'.len_utf8();
        (shown(self.anchor), shown(self.cursor))
    }

    /// Selects from one place to another, with the cursor at the second. They are counted in the
    /// characters on the screen.
    pub fn select(&mut self, from: usize, to: usize) {
        let place = |count: usize| {
            let start = self.text.char_indices().nth(count);
            start.map_or(self.text.len(), |(start, _)| start)
        };
        let (from, to) = (place(from), place(to));
        self.move_to(from, false);
        self.move_to(to, true);
    }

    pub fn is_secret(&self) -> bool {
        self.is_secret
    }

    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    /// Nothing for a password.
    pub fn selected(&self) -> &str {
        if self.is_secret {
            return "";
        }
        &self.text[self.selection()]
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
        self.is_typing = false;
        self.is_completed = false;
    }

    /// Selects the word at a position.
    pub fn select_word(&mut self, position: usize) {
        self.word = self.word_at(position);
        self.anchor = self.word.start;
        self.cursor = self.word.end;
        self.is_typing = false;
        self.is_completed = false;
    }

    /// Selects from the word of `select_word` to the one at a position, both of them whole.
    pub fn select_words_to(&mut self, position: usize) {
        let word = self.word_at(position);
        (self.anchor, self.cursor) = if word.start < self.word.start {
            (self.word.end, word.start)
        } else {
            (self.word.start, word.end)
        };
    }

    fn word_at(&self, position: usize) -> Range<usize> {
        self.text
            .split_word_bound_indices()
            .find(|(start, word)| position < start + word.len())
            .or_else(|| self.text.split_word_bound_indices().next_back())
            .map_or(0..0, |(start, word)| start..start + word.len())
    }

    pub fn move_to(&mut self, position: usize, select: bool) {
        self.cursor = position.min(self.text.len());
        if !select {
            self.anchor = self.cursor;
        }
        self.is_typing = false;
        self.is_completed = false;
    }

    pub fn move_by(&mut self, motion: Motion, select: bool) {
        let selection = self.selection();
        let position = match motion {
            Motion::Left if !select && !selection.is_empty() => selection.start,
            Motion::Right if !select && !selection.is_empty() => selection.end,
            _ => self.after(motion),
        };
        self.move_to(position, select);
    }

    /// Puts text in the place of the selection.
    pub fn insert(&mut self, text: &str) {
        self.composing.clear();
        let text = one_line(text);
        if text.is_empty() {
            return;
        }
        self.drop_completion();
        let is_typing = text.graphemes(true).count() == 1;
        if !(is_typing && self.is_typing && self.selection().is_empty()) {
            self.remember();
        }
        self.replace(self.selection(), &text);
        self.is_typing = is_typing;
    }

    /// Deletes the selection, or what the motion goes over if nothing is selected.
    pub fn delete(&mut self, motion: Motion) {
        if self.drop_completion() {
            return;
        }
        let mut range = self.selection();
        if range.is_empty() {
            let other = self.after(motion);
            range = self.cursor.min(other)..self.cursor.max(other);
        }
        if !range.is_empty() {
            self.remember();
            self.replace(range, "");
            self.is_typing = false;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn undo(&mut self) {
        self.drop_completion();
        if let Some(earlier) = self.undo.pop() {
            let now = self.restore(earlier);
            self.redo.push(now);
        }
    }

    pub fn redo(&mut self) {
        self.drop_completion();
        if let Some(later) = self.redo.pop() {
            let now = self.restore(later);
            self.undo.push(now);
        }
    }

    fn after(&self, motion: Motion) -> usize {
        let (before, after) = self.text.split_at(self.cursor);
        let is_word = |word: &str| word.contains(char::is_alphanumeric);
        match motion {
            Motion::Left => before
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(start, _)| start),
            Motion::Right => after
                .graphemes(true)
                .next()
                .map_or(self.text.len(), |next| self.cursor + next.len()),
            Motion::WordLeft => before
                .split_word_bound_indices()
                .rev()
                .find(|(_, word)| is_word(word))
                .map_or(0, |(start, _)| start),
            Motion::WordRight => after
                .split_word_bound_indices()
                .find(|(_, word)| is_word(word))
                .map_or(self.text.len(), |(start, word)| {
                    self.cursor + start + word.len()
                }),
            Motion::Start => 0,
            Motion::End => self.text.len(),
        }
    }

    fn remember(&mut self) {
        self.redo.clear();
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), self.cursor));
    }

    fn restore(&mut self, (text, cursor): (String, usize)) -> (String, usize) {
        let now = (std::mem::replace(&mut self.text, text), self.cursor);
        self.move_to(cursor, false);
        now
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        self.text.replace_range(range.clone(), text);
        self.cursor = range.start + text.len();
        self.anchor = self.cursor;
    }
}

/// Pasted text can have line breaks, which addresses never have.
fn one_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(text: &str) -> TextField {
        let mut field = TextField::default();
        field.set(text);
        field
    }

    #[test]
    fn typing_and_deleting() {
        let mut field = field("");
        for letter in ["a", "é", "👩‍🚀"] {
            field.insert(letter);
        }
        assert_eq!(field.text(), "aé👩‍🚀");
        field.delete(Motion::Left);
        assert_eq!(field.text(), "aé");
        field.move_by(Motion::Start, false);
        field.delete(Motion::Left);
        field.delete(Motion::Right);
        assert_eq!(field.text(), "é");
    }

    #[test]
    fn selecting() {
        let mut field = field("brave.com/a page");
        field.move_by(Motion::WordLeft, true);
        assert_eq!(field.selected(), "page");
        field.insert("b\nc");
        assert_eq!(field.text(), "brave.com/a bc");
        field.select_word(1);
        assert_eq!(field.selected(), "brave.com");
        field.move_by(Motion::Left, false);
        assert_eq!(field.cursor(), 0);
        field.select_all();
        field.delete(Motion::Left);
        assert_eq!(field.text(), "");
        field.select_word(0);
        assert_eq!(field.selected(), "");
    }

    #[test]
    fn selecting_words() {
        let mut field = field("one two three");
        field.select_word(5);
        assert_eq!(field.selected(), "two");
        field.select_words_to(9);
        assert_eq!(field.selected(), "two three");
        field.select_words_to(1);
        assert_eq!((field.selected(), field.cursor()), ("one two", 0));
        field.select_words_to(4);
        assert_eq!(field.selected(), "two");
    }

    #[test]
    fn secrets() {
        let mut field = TextField::secret();
        field.insert("é1a");
        field.move_by(Motion::Left, false);
        let shown = field.shown();
        assert_eq!((shown.text(), shown.cursor()), ("•••", 6));
        assert_eq!(field.position_of_shown(3), 2);
        assert_eq!(field.position_of_shown(9), 4);
        field.select_all();
        assert_eq!(field.selected(), "");
        field.delete(Motion::Left);
        assert_eq!(field.text(), "");
    }

    #[test]
    fn completing() {
        let mut field = field("");
        field.insert("g");
        field.complete("ithub.com");
        assert_eq!((field.text(), field.typed()), ("github.com", "g"));
        field.insert("i");
        assert_eq!(field.text(), "gi");
        field.complete("thub.com");
        field.delete(Motion::Left);
        assert_eq!((field.text(), field.cursor()), ("gi", 2));
        field.complete("thub.com");
        field.move_by(Motion::Right, false);
        assert_eq!((field.typed(), field.cursor()), ("github.com", 10));
        field.delete(Motion::Left);
        assert_eq!(field.typed(), "github.co");
        field.undo();
        field.complete("/a");
        field.undo();
        assert_eq!(field.text(), "");
    }

    #[test]
    fn undoing() {
        let mut field = field("a");
        field.insert("b");
        field.insert("c");
        field.insert("more");
        field.undo();
        assert_eq!(field.text(), "abc");
        field.undo();
        assert_eq!(field.text(), "a");
        field.undo();
        assert_eq!(field.text(), "a");
        field.redo();
        field.redo();
        assert_eq!(field.text(), "abcmore");
        field.undo();
        field.insert("d");
        field.redo();
        assert_eq!(field.text(), "abcd");
    }
}
