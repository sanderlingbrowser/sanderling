/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: finds misspelled words in text fields and in elements with `contenteditable`, for
//! the wavy lines below them and the menu that corrects them.
//!
//! The browser has the dictionary. It is asked about each word once per process, and its answers
//! come later, so typing waits for nothing. Before a picture is made, only the texts are looked at
//! that have changed since the one before. Layout gets the places without having to lay out again.
//!
//! The page must not get to know any of this: the words that a person has added to their dictionary
//! say something about them.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atomic_refcell::AtomicRefCell;
use embedder_traits::EmbedderMsg;
use embedder_traits::spelling::{
    MOST_WORDS, SpellingAnswer, is_apostrophe, is_in_word, is_worth_a_look, words,
};
use html5ever::local_name;
use js::context::JSContext;
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::inheritance::Castable;
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use servo_base::generic_channel::GenericCallback;
use servo_base::text::Utf16CodeUnits;
use style::values::specified::box_::DisplayOutside;

use crate::dom::Document;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::LayoutDom;
use crate::dom::bindings::trace::CustomTraceable;
use crate::dom::characterdata::CharacterData;
use crate::dom::editing::{EditingContext, TextControlElementEditingContext};
use crate::dom::element::Element;
use crate::dom::execcommand::basecommand::CommandName;
use crate::dom::html::form_controls::input_type::InputType;
use crate::dom::html::form_controls::text_control::TextControlElement;
use crate::dom::html::form_controls::text_input::{
    InputEventType, KeyReaction, SelectionDirection,
};
use crate::dom::html::typing_hints;
use crate::dom::node::Node;
use crate::dom::selection_range::RootedSelectionBoundary;
use crate::dom::text::Text;

/// Of a longer text, only this much around the caret is looked at, in bytes.
const MOST_TEXT: usize = 32 * 1024;
/// After this time, an answer is not waited for any more.
const PATIENCE: Duration = Duration::from_secs(5);
/// How many answers are kept.
const MOST_ANSWERS: usize = 20_000;
/// How many fields keep their lines after they have lost the focus.
const MOST_FIELDS: usize = 8;
/// A text with at least this many words of which most are unknown is in another language.
const ENOUGH_WORDS: usize = 6;

thread_local! {
    /// What the browser has said about words: whether they are misspelled.
    static ANSWERS: RefCell<FxHashMap<String, bool>> = Default::default();
    static IS_OFF: Cell<bool> = const { Cell::new(false) };
    /// Counts how often the answers were forgotten.
    static GENERATION: Cell<u32> = const { Cell::new(0) };
}

/// The user has changed their dictionary, its language, or whether there is one.
pub(crate) fn forget_answers() {
    ANSWERS.with_borrow_mut(FxHashMap::clear);
    IS_OFF.set(false);
    GENERATION.set(GENERATION.get().wrapping_add(1));
}

/// An element whose text is looked at: a text field, or one with `contenteditable`.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Field {
    host: Dom<Node>,
    /// The version of its content that was looked at last.
    version: Option<u64>,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Marked {
    text: Dom<Node>,
    /// In characters.
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with layout"]
    places: Arc<[Range<u32>]>,
}

/// The word that is being typed. It gets no line before the caret has left it.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Typing {
    text: Dom<Node>,
    start: u32,
    end: u32,
}

#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Spelling {
    fields: RefCell<Vec<Field>>,
    /// The texts with misspelled words, by their address.
    marked: AtomicRefCell<FxHashMap<usize, Marked>>,
    typing: RefCell<Option<Typing>>,
    /// The words that the browser has not answered about yet, and the texts that they are in.
    asked: RefCell<FxHashSet<String>>,
    waiting: RefCell<Vec<Dom<Node>>>,
    /// Since when a question is on its way. There is one at a time, so that a page that writes new
    /// words all the time doesn't ask faster than the browser answers.
    #[ignore_malloc_size_of = "Small"]
    asking_since: Cell<Option<Instant>>,
}

/// A misspelled word that a menu is about.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Misspelling {
    text: Dom<Node>,
    /// In UTF-16 code units.
    start: u32,
    end: u32,
    word: String,
}

type Caret = (DomRoot<Node>, u32);

fn address(node: &Node) -> usize {
    std::ptr::from_ref(node) as usize
}

fn text_control(node: &Node) -> Option<TextControlElementEditingContext> {
    match EditingContext::try_from(node) {
        Ok(EditingContext::TextControl(element)) => Some(element),
        _ => None,
    }
}

impl TextControlElementEditingContext {
    /// Whether people write sentences in this field. Names, addresses and passwords have no
    /// mistakes that a dictionary could find.
    fn is_for_prose(&self) -> bool {
        let element = match self {
            Self::TextArea(element) => return !element.is_read_only_or_disabled(),
            Self::Input(element) => element,
        };
        let autocomplete = typing_hints::autocomplete(element.upcast());
        matches!(
            *element.input_type(),
            InputType::Text(_) | InputType::Search(_)
        ) && !element.was_password()
            && !element.is_read_only_or_disabled()
            && matches!(&*autocomplete.str(), "" | "on" | "off")
    }

    fn value_text(&self) -> Option<DomRoot<Node>> {
        self.text_control_element()
            .value_character_data()
            .map(DomRoot::upcast)
    }
}

/// The element that the user writes in, if anywhere.
fn focused_host(document: &Document) -> Option<DomRoot<Node>> {
    let focused = {
        let area = document.focus_handler().focused_area();
        DomRoot::from_ref(area.element()?.upcast::<Node>())
    };
    if text_control(&focused).is_some() {
        return Some(focused);
    }
    focused.editing_host_of()
}

fn is_checked(host: &Node) -> bool {
    if text_control(host).is_some_and(|element| !element.is_for_prose()) {
        return false;
    }
    let Some(element) = host.downcast::<Element>() else {
        return false;
    };
    // So far, all dictionaries are English.
    let is_foreign = host
        .get_lang()
        .is_some_and(|language| !language.is_empty() && !is_english(&language));
    !is_foreign && typing_hints::is_spell_checked(element)
}

fn is_english(language: &str) -> bool {
    language
        .split(['-', '_'])
        .next()
        .is_some_and(|language| language.eq_ignore_ascii_case("en"))
}

/// Where the user writes now.
fn caret_in(document: &Document, host: &Node) -> Option<Caret> {
    if let Some(element) = text_control(host) {
        let offset = element
            .text_control_element()
            .text_input()
            .edit_point_utf16_offset();
        return Some((element.value_text()?, offset.0));
    }
    let focus = document.selection()?.composed_focus_position()?;
    Some((focus.container, focus.offset))
}

/// The texts of a field that have changed since a version, which makes everything newer that is
/// around them.
fn changed_texts(host: &Node, since: Option<u64>) -> Vec<DomRoot<Node>> {
    if let Some(element) = text_control(host) {
        return element.value_text().into_iter().collect();
    }
    let mut found = Vec::new();
    let mut rest = vec![DomRoot::from_ref(host)];
    while let Some(node) = rest.pop() {
        if since.is_some_and(|since| node.inclusive_descendants_version() <= since) {
            continue;
        }
        if node.is::<Text>() {
            found.push(node);
        } else if *node == *host || !is_left_out(&node) {
            rest.extend(node.children());
        }
    }
    found
}

/// Whether this part of an editable element is not written by the user, or is no prose.
fn is_left_out(node: &Node) -> bool {
    let Some(element) = node.downcast::<Element>() else {
        return true;
    };
    let is_false = |name| {
        element
            .get_attribute_string_value(&name)
            .is_some_and(|value| value.eq_ignore_ascii_case("false"))
    };
    matches!(
        *element.local_name(),
        local_name!("code")
            | local_name!("pre")
            | local_name!("kbd")
            | local_name!("samp")
            | local_name!("script")
            | local_name!("style")
            | local_name!("textarea")
            | local_name!("select")
    ) || is_false(local_name!("contenteditable"))
        || is_false(local_name!("spellcheck"))
}

/// Whether the word at the start or the end of a text goes on in the one next to it, as in
/// `w<b>or</b>d`.
fn goes_on(text: &Node, is_forward: bool) -> bool {
    let is_inline = |node: &Node| {
        node.downcast::<Element>()
            .and_then(Element::style_without_reflow)
            .is_some_and(|style| style.get_box().display.outside() == DisplayOutside::Inline)
    };
    let mut node = DomRoot::from_ref(text);
    loop {
        let sibling = match is_forward {
            true => node.GetNextSibling(),
            false => node.GetPreviousSibling(),
        };
        let Some(mut next) = sibling else {
            match node.GetParentNode() {
                Some(parent) if is_inline(&parent) => node = parent,
                _ => return false,
            }
            continue;
        };
        // Goes into elements that are in the same line.
        while is_inline(&next) {
            let child = match is_forward {
                true => next.GetFirstChild(),
                false => next.GetLastChild(),
            };
            match child {
                Some(child) => next = child,
                None => break,
            }
        }
        if let Some(data) = next
            .downcast::<CharacterData>()
            .filter(|_| next.is::<Text>())
        {
            let data = data.data();
            let character = match is_forward {
                true => data.chars().next(),
                false => data.chars().next_back(),
            };
            if let Some(character) = character {
                return is_in_word(character) || is_apostrophe(character);
            }
        } else if next.is::<Element>() && !is_inline(&next) {
            return false;
        }
        node = next;
    }
}

/// The part of a long text around a place, without cutting words.
fn part_around(text: &str, caret: Option<u32>) -> Range<usize> {
    if text.len() <= MOST_TEXT {
        return 0..text.len();
    }
    let caret = caret.map_or(0, |caret| {
        Utf16CodeUnits(caret)
            .to_utf8_code_units_in(servo_base::text::AssumeUnder4GB, text)
            .0 as usize
    });
    let start = text.floor_char_boundary(caret.saturating_sub(MOST_TEXT / 2));
    let end = text.ceil_char_boundary((start + MOST_TEXT).min(text.len()));
    let start = match start {
        0 => 0,
        _ => text[start..end]
            .find(char::is_whitespace)
            .map_or(end, |space| start + space),
    };
    let end = match end == text.len() {
        true => end,
        false => text[start..end]
            .rfind(char::is_whitespace)
            .map_or(start, |space| start + space),
    };
    start..end
}

impl Spelling {
    /// Looks at what has changed. Call this before layout makes a new picture.
    pub(crate) fn update(&self, document: &Document) {
        if IS_OFF.get() {
            return;
        }
        let focused = focused_host(document);
        if focused.is_none() && self.fields.borrow().is_empty() {
            return;
        }
        if let Some(host) = &focused
            && !self
                .fields
                .borrow()
                .iter()
                .any(|field| *field.host == **host)
            && is_checked(host)
        {
            self.add_field(host);
        }
        let caret = focused.as_ref().and_then(|host| caret_in(document, host));

        let mut questions = Vec::new();
        let hosts: Vec<_> = self
            .fields
            .borrow()
            .iter()
            .map(|field| (field.host.as_rooted(), field.version))
            .collect();
        for (host, since) in hosts {
            let root = match text_control(&host) {
                Some(element) => element.value_text(),
                None => Some(host.clone()),
            };
            let version = root.map_or(0, |root| root.inclusive_descendants_version());
            let is_connected = host.is_connected();
            if is_connected && Some(version) == since {
                continue;
            }
            if !is_connected || !is_checked(&host) {
                self.remove_field(document, &host);
                continue;
            }
            for field in self.fields.borrow_mut().iter_mut() {
                if *field.host == *host {
                    field.version = Some(version);
                }
            }
            for text in changed_texts(&host, since) {
                // What was there before is not being typed.
                self.check(
                    document,
                    &text,
                    caret.as_ref(),
                    since.is_some(),
                    &mut questions,
                );
            }
            self.marked
                .borrow_mut()
                .retain(|_, marked| marked.text.is_connected());
        }

        let left = self.typing.borrow().as_ref().and_then(|typing| {
            let is_there = caret.as_ref().is_some_and(|(text, offset)| {
                **text == *typing.text && (typing.start..=typing.end).contains(offset)
            });
            (!is_there).then(|| typing.text.as_rooted())
        });
        if let Some(text) = left {
            self.typing.take();
            if text.is_connected() {
                self.check(document, &text, caret.as_ref(), false, &mut questions);
            }
        }
        self.ask(document, questions);
    }

    pub(crate) fn looks_at_something(&self) -> bool {
        !self.fields.borrow().is_empty()
    }

    fn add_field(&self, host: &Node) {
        let mut fields = self.fields.borrow_mut();
        if fields.len() >= MOST_FIELDS {
            let oldest = fields.remove(0).host.as_rooted();
            drop(fields);
            self.marked
                .borrow_mut()
                .retain(|_, marked| !is_in(&marked.text, &oldest));
            fields = self.fields.borrow_mut();
        }
        fields.push(Field {
            host: Dom::from_ref(host),
            version: None,
        });
    }

    fn remove_field(&self, document: &Document, host: &Node) {
        self.fields
            .borrow_mut()
            .retain(|field| *field.host != *host);
        let texts: Vec<_> = self
            .marked
            .borrow()
            .values()
            .filter(|marked| !marked.text.is_connected() || is_in(&marked.text, host))
            .map(|marked| marked.text.as_rooted())
            .collect();
        for text in texts {
            self.mark(document, &text, Vec::new());
        }
    }

    /// Finds the misspelled words in a text. Those that nothing is known about yet are added to
    /// `questions`.
    fn check(
        &self,
        document: &Document,
        text: &DomRoot<Node>,
        caret: Option<&Caret>,
        may_be_typing: bool,
        questions: &mut Vec<String>,
    ) {
        let Some(data) = text.downcast::<CharacterData>() else {
            return;
        };
        let data = data.data();
        let caret = caret
            .filter(|(node, _)| node == text)
            .map(|(_, offset)| *offset);
        let mut places = Vec::new();
        let mut known = FxHashSet::default();
        let mut wrong = FxHashSet::default();
        let mut is_waiting = false;
        for word in words(&data, part_around(&data, caret)) {
            let written = &data[word.bytes.clone()];
            if !is_worth_a_look(written) {
                continue;
            }
            if may_be_typing
                && let Some(caret) = caret
                && (word.utf16.start..=word.utf16.end).contains(&caret)
            {
                *self.typing.borrow_mut() = Some(Typing {
                    text: Dom::from_ref(&**text),
                    start: word.utf16.start,
                    end: word.utf16.end,
                });
                continue;
            }
            if (word.bytes.start == 0 && goes_on(text, false))
                || (word.bytes.end == data.len() && goes_on(text, true))
            {
                continue;
            }
            let spelled = written.replace('’', "'");
            let answer = ANSWERS.with_borrow(|answers| answers.get(&spelled).copied());
            match answer {
                Some(true) => {
                    places.push(word.characters);
                    wrong.insert(spelled);
                }
                Some(false) => {
                    known.insert(spelled);
                }
                None => {
                    is_waiting = true;
                    if self.asked.borrow_mut().insert(spelled.clone()) {
                        questions.push(spelled);
                    }
                }
            }
        }
        drop(data);
        if wrong.len() + known.len() >= ENOUGH_WORDS && wrong.len() > known.len() {
            places.clear();
        }
        if is_waiting && !self.waiting.borrow().iter().any(|other| **other == **text) {
            self.waiting.borrow_mut().push(Dom::from_ref(&**text));
        }
        self.mark(document, text, places);
    }

    fn mark(&self, document: &Document, text: &Node, places: Vec<Range<u32>>) {
        let places: Option<Arc<[_]>> = (!places.is_empty()).then(|| places.into());
        let mut marked = self.marked.borrow_mut();
        if marked.get(&address(text)).map(|marked| &*marked.places) == places.as_deref() {
            return;
        }
        match &places {
            Some(places) => {
                let marks = Marked {
                    text: Dom::from_ref(text),
                    places: places.clone(),
                };
                marked.insert(address(text), marks);
            }
            None => {
                marked.remove(&address(text));
            }
        }
        drop(marked);
        // A text that has changed gets a new box, which asks for the places.
        if text
            .downcast::<CharacterData>()
            .is_some_and(|text| text.set_misspellings(places))
        {
            document.window().layout().set_needs_new_display_list();
        }
    }

    fn ask(&self, document: &Document, mut questions: Vec<String>) {
        if questions.is_empty() {
            return;
        }
        let is_asking = (self.asking_since.get()).is_some_and(|since| since.elapsed() < PATIENCE);
        // The others are found again when the answer comes: their texts are waiting for it.
        for later in questions.drain(
            if is_asking {
                0
            } else {
                MOST_WORDS.min(questions.len())
            }..,
        ) {
            self.asked.borrow_mut().remove(&later);
        }
        if is_asking {
            return;
        }
        let asked = questions.clone();
        let generation = GENERATION.get();
        let trusted = Trusted::new(document);
        let task_source = document
            .global()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let callback = GenericCallback::new(move |answer| {
            let Ok(answer) = answer else {
                return;
            };
            let (trusted, asked) = (trusted.clone(), asked.clone());
            task_source.queue(task!(spelling_answer: move || {
                let document = trusted.root();
                document.spelling().hear(&document, generation, asked, answer);
            }));
        });
        match callback {
            Ok(callback) => {
                self.asking_since.set(Some(Instant::now()));
                document
                    .window()
                    .send_to_embedder(EmbedderMsg::CheckSpelling(
                        document.webview_id(),
                        questions,
                        callback,
                    ));
            }
            Err(error) => warn!("Could not ask about the spelling: {error:?}"),
        }
    }

    fn hear(
        &self,
        document: &Document,
        generation: u32,
        words: Vec<String>,
        answer: SpellingAnswer,
    ) {
        self.asking_since.set(None);
        {
            let mut asked = self.asked.borrow_mut();
            for word in &words {
                asked.remove(word);
            }
        }
        match answer {
            // The user has changed something since. The texts are asked about again.
            _ if generation != GENERATION.get() => {}
            SpellingAnswer::Off => {
                IS_OFF.set(true);
                self.forget(document);
                return;
            }
            SpellingAnswer::Misspelled(are_misspelled) => ANSWERS.with_borrow_mut(|answers| {
                if answers.len() > MOST_ANSWERS {
                    answers.clear();
                }
                answers.extend(words.into_iter().zip(are_misspelled));
            }),
        }
        let caret = focused_host(document).and_then(|host| caret_in(document, &host));
        let waiting: Vec<_> = self
            .waiting
            .take()
            .iter()
            .map(|text| text.as_rooted())
            .collect();
        let mut questions = Vec::new();
        for text in waiting {
            if text.is_connected() {
                let is_typed_in =
                    (self.typing.borrow().as_ref()).is_some_and(|typing| *typing.text == *text);
                self.check(document, &text, caret.as_ref(), is_typed_in, &mut questions);
            }
        }
        self.ask(document, questions);
    }

    fn forget(&self, document: &Document) {
        self.typing.take();
        self.waiting.take();
        self.asked.take();
        let hosts: Vec<_> = self
            .fields
            .borrow()
            .iter()
            .map(|field| field.host.as_rooted())
            .collect();
        for host in hosts {
            self.remove_field(document, &host);
        }
    }

    /// Call this after [`forget_answers`].
    pub(crate) fn look_again(&self, document: &Document) {
        self.forget(document);
        if document.is_fully_active() {
            document.window().layout().set_needs_new_display_list();
        }
    }

    /// Where the user writes now, if spelling is checked there.
    pub(crate) fn caret(&self, document: &Document) -> Option<RootedSelectionBoundary> {
        let (text, offset) = caret_in(document, &*focused_host(document)?)?;
        Some(RootedSelectionBoundary::new_with_utf16_offset(text, offset))
    }

    /// The misspelled word at a place in a text.
    pub(crate) fn misspelling_at(
        &self,
        place: &RootedSelectionBoundary,
    ) -> Option<(DomRoot<Node>, Range<u32>, String)> {
        let marked = self.marked.borrow();
        let places = &marked.get(&address(&place.container))?.places;
        let data = place.container.downcast::<CharacterData>()?.data();
        places.iter().find_map(|characters| {
            let length = (characters.end - characters.start) as usize;
            let before = data.chars().take(characters.start as usize);
            let start: u32 = before.map(|character| character.len_utf16() as u32).sum();
            let word: String = data
                .chars()
                .skip(characters.start as usize)
                .take(length)
                .collect();
            let end = start + word.encode_utf16().count() as u32;
            (start..=end)
                .contains(&place.offset)
                .then(|| (place.container.clone(), start..end, word))
        })
    }
}

fn is_in(text: &Node, host: &Node) -> bool {
    host.is_shadow_including_inclusive_ancestor_of(text)
}

impl Misspelling {
    pub(crate) fn new(text: &Node, place: Range<u32>, word: String) -> Self {
        Self {
            text: Dom::from_ref(text),
            start: place.start,
            end: place.end,
            word,
        }
    }

    /// Puts another word in place of this one, unless the page has changed the text meanwhile.
    pub(crate) fn correct(&self, cx: &mut JSContext, correction: &str) {
        let text = self.text.as_rooted();
        let is_same = text.downcast::<CharacterData>().is_some_and(|data| {
            let data: Vec<u16> = data.data().encode_utf16().collect();
            data.get(self.start as usize..self.end as usize)
                .is_some_and(|word| word.iter().copied().eq(self.word.encode_utf16()))
        });
        if !is_same || !text.is_connected() {
            return;
        }
        let document = text.owner_doc();
        match document.editing_context(cx.no_gc(), &text) {
            EditingContext::TextControl(element) => {
                let element = element.text_control_element();
                if element.is_read_only_or_disabled() {
                    return;
                }
                element.text_input_mut().set_selection_range_utf16(
                    Utf16CodeUnits(self.start),
                    Utf16CodeUnits(self.end),
                    SelectionDirection::None,
                );
                element.maybe_update_shared_selection();
                let kind = InputEventType::InsertReplacementText;
                if element.fire_beforeinput_event(cx, Some(correction), kind) {
                    return;
                }
                element.text_input_mut().insert(correction);
                element.handle_key_reaction(
                    cx,
                    KeyReaction::DispatchInput(Some(correction.to_owned()), kind),
                );
            }
            EditingContext::Document(document) => {
                let Some(selection) = document.selection() else {
                    return;
                };
                let place =
                    |offset| RootedSelectionBoundary::new_with_utf16_offset(text.clone(), offset);
                selection.set_anchor_and_focus(cx, &place(self.start), &place(self.end));
                let input = document.input_with_text(cx, "insertReplacementText", correction);
                if document.prepare_edit(cx, &input) {
                    document.apply_prepared_edit(
                        cx,
                        CommandName::InsertText,
                        DOMString::from(correction),
                        &input,
                    );
                }
            }
        }
    }
}

impl<'dom> LayoutDom<'dom, Document> {
    /// The misspelled parts of a text, in characters.
    pub(crate) fn misspellings_for_layout(
        self,
        text: LayoutDom<'dom, Node>,
    ) -> Option<Arc<[Range<u32>]>> {
        let spelling = self.unsafe_get().spelling();
        let marked = spelling.marked.borrow();
        if marked.is_empty() {
            return None;
        }
        let address = address(text.unsafe_get());
        Some(marked.get(&address)?.places.clone())
    }
}
