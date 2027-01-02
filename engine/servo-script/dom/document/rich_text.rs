/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what a person does in an element with `contenteditable`, such as the text boxes of
//! chats and mail programs: moving the caret, typing, deleting, pasting and input methods. The
//! changes themselves are made by the commands of `document.execCommand()`, which Servo has.
//! `edit_history.rs` takes them back.
//!
//! Most pages use an editor written in JavaScript. Those editors listen to `beforeinput`, `input`
//! and `selectionchange`, or look at what has changed in the document, so the events have to tell
//! what will change and come in the order of other browsers.

use app_units::Au;
use embedder_traits::{EditingDirection, EditingMotion, ModifySelection};
use euclid::default::Point2D as UntypedPoint2D;
use euclid::{Point2D, Rect, Size2D};
use html5ever::local_name;
use js::context::JSContext;
use layout_api::{BoxAreaType, QueryMsg, ScrollContainerQueryFlags};
use script_bindings::codegen::GenericBindings::ElementBinding::ScrollLogicalPosition;
use script_bindings::codegen::GenericBindings::HTMLElementBinding::HTMLElementMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::codegen::GenericBindings::SelectionBinding::SelectionMethods;
use script_bindings::codegen::GenericBindings::TextEventBinding::TextEventMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::ScrollBehavior;
use script_bindings::inheritance::Castable;
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use servo_base::text::{RangeAny, Utf16CodeUnits};
use style::computed_values::white_space_collapse::T as WhiteSpaceCollapse;
use style::values::specified::box_::DisplayOutside;
use style_traits::CSSPixel;
use unicode_segmentation::UnicodeSegmentation;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::characterdata::CharacterData;
use crate::dom::datatransfer::DataTransfer;
use crate::dom::edit_history::is_typing;
use crate::dom::element::Element;
use crate::dom::event::Event;
use crate::dom::event::inputevent::{InputEvent, InputEventFlags};
use crate::dom::execcommand::basecommand::CommandName;
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;
use crate::dom::selection::Selection;
use crate::dom::selection_range::RootedSelectionBoundary;
use crate::dom::staticrange::StaticRange;
use crate::dom::text::Text;
use crate::dom::textevent::TextEvent;
use crate::dom::window::scrolling_box::ScrollAxisState;
use crate::dom::{Document, NodeTraits};

/// Stands for something that is not text, such as an image, in [`Content::text`].
const OBJECT: char = '\u{fffc}';

/// How many lines the keys "page up" and "page down" move the caret.
const LINES_OF_PAGE: usize = 12;

/// A place in the document: an index in [`Content::nodes`], and an offset like that of a range.
type Place = (usize, u32);

struct Character {
    character: char,
    before: Place,
    after: Place,
}

/// Something that only counts if there is more behind it in the same paragraph: a space that may
/// be at the end of a line, where it is not shown, or a `<br>`, which does nothing at the end of a
/// paragraph except to keep it from being empty.
struct Pending {
    character: Character,
    is_followed_by_target: bool,
}

/// The visible text of an element as one string, with where each character is in the document.
/// Paragraphs are separated by a line feed. The caret can be before and after each character.
#[derive(Default)]
struct Content {
    nodes: Vec<DomRoot<Node>>,
    characters: Vec<Character>,
    /// Where the first paragraph starts, once there is one.
    first: Option<Place>,
    /// Behind what was added last.
    last: Place,
    is_new_paragraph: bool,
    pending: Option<Pending>,
    /// Where the caret is, as an index in [`Self::characters`].
    target: Option<usize>,
    is_target_in_next_paragraph: bool,
}

impl Content {
    /// Styles have to be up to date.
    fn new(element: &Node, target: &RootedSelectionBoundary) -> Self {
        let mut content = Self::default();
        content.add_children(element, target);
        if content.first.is_none() {
            content.start_paragraph_if_needed((0, 0));
        }
        content.end_paragraph();
        if content.is_target_in_next_paragraph {
            content.target = Some(content.characters.len());
        }
        content
    }

    fn start_paragraph_if_needed(&mut self, place: Place) {
        if self.first.is_none() {
            self.first = Some(place);
        } else if self.is_new_paragraph {
            self.characters.push(Character {
                character: '\n',
                before: self.last,
                after: place,
            });
        } else {
            return;
        }
        self.is_new_paragraph = false;
        self.last = place;
        if std::mem::take(&mut self.is_target_in_next_paragraph) {
            self.target = Some(self.characters.len());
        }
    }

    fn end_paragraph(&mut self) {
        if self
            .pending
            .take()
            .is_some_and(|pending| pending.is_followed_by_target)
        {
            self.target = Some(self.characters.len());
        }
        self.is_new_paragraph |= self.first.is_some();
    }

    fn add(&mut self, character: Character) {
        self.add_pending();
        self.start_paragraph_if_needed(character.before);
        self.last = character.after;
        self.characters.push(character);
    }

    fn add_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.last = pending.character.after;
            self.characters.push(pending.character);
            if pending.is_followed_by_target {
                self.target = Some(self.characters.len());
            }
        }
    }

    fn set_target_here(&mut self) {
        if self.target.is_some() || self.is_target_in_next_paragraph {
            return;
        }
        if let Some(pending) = &mut self.pending {
            pending.is_followed_by_target = true;
        } else if self.first.is_none() || self.is_new_paragraph {
            self.is_target_in_next_paragraph = true;
        } else {
            self.target = Some(self.characters.len());
        }
    }

    fn add_children(&mut self, parent: &Node, target: &RootedSelectionBoundary) {
        let index_of_parent = self.nodes.len();
        self.nodes.push(DomRoot::from_ref(parent));
        let is_target = *target.container == *parent;
        let mut offset = 0;
        for child in parent.children() {
            if is_target && target.offset == offset {
                self.set_target_here();
            }
            self.add_node(&child, (index_of_parent, offset), target);
            offset += 1;
        }
        if is_target && target.offset >= offset {
            self.set_target_here();
        }
    }

    fn add_node(&mut self, node: &Node, before: Place, target: &RootedSelectionBoundary) {
        let after = (before.0, before.1 + 1);
        if let Some(text) = node.downcast::<Text>() {
            self.add_text(node, text, target);
            return;
        }
        let Some(element) = node.downcast::<Element>() else {
            return;
        };
        if node.is::<HTMLBRElement>() {
            self.add_pending();
            self.start_paragraph_if_needed(before);
            self.pending = Some(Pending {
                character: Character {
                    character: '\n',
                    before,
                    after,
                },
                is_followed_by_target: *target.container == *node,
            });
            return;
        }
        let Some(display) = display_of(element) else {
            return;
        };
        let is_block = is_block(display);
        if is_block {
            self.end_paragraph();
        }
        if is_object(element) {
            self.add(Character {
                character: OBJECT,
                before,
                after,
            });
            if node.is_inclusive_ancestor_of(&target.container) {
                self.set_target_here();
            }
        } else {
            self.add_children(node, target);
        }
        if is_block {
            self.end_paragraph();
        }
    }

    fn add_text(&mut self, node: &Node, text: &Text, target: &RootedSelectionBoundary) {
        let index = self.nodes.len();
        self.nodes.push(DomRoot::from_ref(node));
        let mut target = (*target.container == *node).then_some(target.offset);
        let style = node
            .GetParentElement()
            .and_then(|parent| parent.style_without_reflow());
        let (keeps_spaces, keeps_breaks) = match style
            .map(|style| style.get_inherited_text().white_space_collapse)
        {
            None | Some(WhiteSpaceCollapse::Collapse) => (false, false),
            Some(WhiteSpaceCollapse::PreserveBreaks) => (false, true),
            Some(_) => (true, true),
        };

        let mut offset = 0;
        for character in text.upcast::<CharacterData>().data().chars() {
            if target.is_some_and(|target| offset >= target) {
                target = None;
                self.set_target_here();
            }
            let before = (index, offset);
            offset += character.len_utf16() as u32;
            let after = (index, offset);

            // Editors put this into empty paragraphs, to have a place for the caret.
            if character == '\u{feff}' {
                if self.pending.is_none() {
                    self.start_paragraph_if_needed(before);
                }
                continue;
            }
            let is_kept = match character {
                '\n' => keeps_breaks,
                ' ' | '\t' | '\r' => keeps_spaces,
                _ => true,
            };
            if is_kept {
                self.add(Character {
                    character,
                    before,
                    after,
                });
                continue;
            }
            match &mut self.pending {
                Some(pending) if pending.character.character == ' ' => {
                    pending.character.after = after;
                },
                // Behind a line break, spaces are not shown.
                Some(_) => {},
                None => {
                    let is_at_start = self.is_new_paragraph ||
                        self.first.is_none() ||
                        self.characters
                            .last()
                            .is_none_or(|last| last.character == '\n');
                    if !is_at_start {
                        self.pending = Some(Pending {
                            character: Character {
                                character: ' ',
                                before,
                                after,
                            },
                            is_followed_by_target: false,
                        });
                    }
                },
            }
        }
        if target.is_some() {
            self.set_target_here();
        }
    }

    fn boundary(&self, place: Place) -> RootedSelectionBoundary {
        RootedSelectionBoundary::new_with_utf16_offset(self.nodes[place.0].clone(), place.1)
    }

    /// Where the caret is before the character with this index. When it has come from the left,
    /// it stays in the element of the character on the left, to go on in the same style.
    fn place(&self, index: usize, direction: EditingDirection) -> RootedSelectionBoundary {
        let place = match direction {
            EditingDirection::Backward if index < self.characters.len() => {
                self.characters[index].before
            },
            _ if index == 0 => self.first.unwrap_or_default(),
            _ => self.characters[index - 1].after,
        };
        self.boundary(place)
    }

    fn text(&self, range: std::ops::Range<usize>) -> String {
        self.characters[range]
            .iter()
            .map(|character| character.character)
            .collect()
    }

    fn is_space(&self, index: usize) -> bool {
        let character = self.characters[index].character;
        character != '\n' && character.is_whitespace()
    }

    fn next(&self, index: usize, motion: EditingMotion) -> usize {
        let len = self.characters.len();
        if index >= len || motion == EditingMotion::DocumentStartOrEnd {
            return len;
        }
        if self.characters[index].character == '\n' {
            return index + 1;
        }
        let line = (index..len)
            .find(|index| self.characters[*index].character == '\n')
            .unwrap_or(len);
        if motion != EditingMotion::Word {
            // The longest graphemes in use, families of emoji, have about ten characters.
            let text = self.text(index..line.min(index + 64));
            let grapheme = text.graphemes(true).next().unwrap_or_default();
            return index + grapheme.chars().count().max(1);
        }
        let mut end = index;
        if !self.is_space(index) {
            let text = self.text(index..line);
            end += text
                .split_word_bounds()
                .next()
                .map_or(1, |word| word.chars().count());
        }
        while end < line && self.is_space(end) {
            end += 1;
        }
        end
    }

    fn previous(&self, index: usize, motion: EditingMotion) -> usize {
        if index == 0 || motion == EditingMotion::DocumentStartOrEnd {
            return 0;
        }
        if self.characters[index - 1].character == '\n' {
            return index - 1;
        }
        let line = (0..index)
            .rev()
            .find(|index| self.characters[*index].character == '\n')
            .map_or(0, |index| index + 1);
        if motion != EditingMotion::Word {
            let text = self.text(line.max(index.saturating_sub(64))..index);
            let grapheme = text.graphemes(true).next_back().unwrap_or_default();
            return index - grapheme.chars().count().max(1);
        }
        let mut end = index;
        while end > line && self.is_space(end - 1) {
            end -= 1;
        }
        if end == line {
            return line;
        }
        let text = self.text(line..end);
        end - text
            .split_word_bounds()
            .next_back()
            .map_or(1, |word| word.chars().count())
    }

    fn step(&self, index: usize, direction: EditingDirection, motion: EditingMotion) -> usize {
        match direction {
            EditingDirection::Forward => self.next(index, motion),
            EditingDirection::Backward => self.previous(index, motion),
        }
    }
}

/// `None` if the element is not shown.
fn display_of(element: &Element) -> Option<DisplayOutside> {
    let style = element.style_without_reflow()?;
    let display = style.get_box().display;
    (!display.is_none()).then(|| display.outside())
}

fn is_block(display: DisplayOutside) -> bool {
    display != DisplayOutside::Inline && display != DisplayOutside::None
}

/// Whether the caret can only be in front of or behind the element.
fn is_object(element: &Element) -> bool {
    matches!(
        *element.local_name(),
        local_name!("img") |
            local_name!("video") |
            local_name!("audio") |
            local_name!("canvas") |
            local_name!("svg") |
            local_name!("math") |
            local_name!("iframe") |
            local_name!("object") |
            local_name!("embed") |
            local_name!("input") |
            local_name!("textarea") |
            local_name!("select") |
            local_name!("button") |
            local_name!("hr")
    ) || element
        .downcast::<HTMLElement>()
        .is_some_and(|element| element.ContentEditable().str() == "false")
}

/// What `beforeinput` and `input` tell the page.
#[derive(Default)]
pub(crate) struct Input {
    pub(crate) input_type: &'static str,
    pub(crate) data: Option<DOMString>,
    pub(crate) data_transfer: Option<DomRoot<DataTransfer>>,
    pub(crate) is_composing: bool,
}

impl Input {
    pub(crate) fn new(input_type: &'static str, data: Option<&str>) -> Self {
        Self {
            input_type,
            data: data.map(DOMString::from),
            ..Default::default()
        }
    }
}

/// What to delete if nothing is selected.
type Deletion = (EditingDirection, EditingMotion);

/// The text that an input method has not finished yet.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Composition {
    node: Dom<Node>,
    start: u32,
    end: u32,
}

impl Composition {
    pub(crate) fn rooted(&self) -> (DomRoot<Node>, u32, u32) {
        (self.node.as_rooted(), self.start, self.end)
    }
}

/// The column that the caret keeps when it moves up and down through shorter lines.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Column {
    pub(crate) node: Dom<Node>,
    pub(crate) offset: u32,
    #[no_trace]
    pub(crate) x: Au,
}

impl Column {
    pub(crate) fn at(&self, node: &Node, offset: u32) -> Option<Au> {
        (*self.node == *node && self.offset == offset).then_some(self.x)
    }
}

impl Document {
    /// The editable element that the selection is in, if all of it is in one.
    pub(crate) fn selected_editing_host(&self) -> Option<DomRoot<Node>> {
        let selection = self.selection()?;
        let host = selection
            .composed_focus_position()?
            .container
            .editing_host_of()?;
        let anchor = selection.composed_anchor_position()?.container;
        host.is_inclusive_ancestor_of(&anchor).then_some(host)
    }

    /// Moves the caret or the end of the selection. Returns false outside of editable content.
    pub(crate) fn move_caret(
        &self,
        cx: &mut JSContext,
        direction: EditingDirection,
        motion: EditingMotion,
        modify_selection: ModifySelection,
    ) -> bool {
        let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) else {
            return false;
        };
        let extends = matches!(modify_selection, ModifySelection::Yes);
        self.move_focus_of_selection(cx, &host, &selection, direction, motion, extends);
        self.scroll_to_caret(cx, &selection);
        true
    }

    /// <https://w3c.github.io/selection-api/#dom-selection-modify>
    pub(crate) fn modify_selection(
        &self,
        cx: &mut JSContext,
        selection: &Selection,
        alter: &str,
        direction: &str,
        granularity: &str,
    ) {
        let extends = match alter {
            "move" => false,
            "extend" => true,
            _ => return,
        };
        let direction = match direction {
            "forward" | "right" => EditingDirection::Forward,
            "backward" | "left" => EditingDirection::Backward,
            _ => return,
        };
        let motion = match granularity {
            "character" => EditingMotion::Grapheme,
            "word" => EditingMotion::Word,
            "line" => EditingMotion::Line,
            "lineboundary" => EditingMotion::LineStartOrEnd,
            "documentboundary" => EditingMotion::DocumentStartOrEnd,
            _ => return,
        };
        let Some(focus) = selection.composed_focus_position() else {
            return;
        };
        let Some(area) = focus
            .container
            .editing_host_of()
            .or_else(|| self.GetBody().map(DomRoot::upcast::<Node>))
            .filter(|area| area.is_inclusive_ancestor_of(&focus.container))
        else {
            return;
        };
        self.move_focus_of_selection(cx, &area, selection, direction, motion, extends);
    }

    fn move_focus_of_selection(
        &self,
        cx: &mut JSContext,
        area: &Node,
        selection: &Selection,
        direction: EditingDirection,
        motion: EditingMotion,
        extends: bool,
    ) {
        let (Some(focus), Some(anchor)) = (
            selection.composed_focus_position(),
            selection.composed_anchor_position(),
        ) else {
            return;
        };

        // Without Shift, the arrow keys go to one end of what is selected.
        if !extends && focus != anchor && motion == EditingMotion::Grapheme {
            let _ = match direction {
                EditingDirection::Forward => selection.CollapseToEnd(cx),
                EditingDirection::Backward => selection.CollapseToStart(cx),
            };
            return;
        }

        // Sanderling: `Content::new` and caret navigation inspect layout boxes and rendered text.
        self.window().layout_reflow(cx, QueryMsg::BoxTreeQuery);
        let mut column = None;
        let new_focus = match motion {
            EditingMotion::Line | EditingMotion::Page => {
                let count = if motion == EditingMotion::Page {
                    LINES_OF_PAGE
                } else {
                    1
                };
                let mut place = focus.clone();
                for _ in 0..count {
                    match self.place_in_other_line(cx, area, &place, direction, &mut column) {
                        Some(new_place) => place = new_place,
                        // In the first or last line, only a selection goes on to its end.
                        None => {
                            if extends {
                                let content = Content::new(area, &place);
                                let end = content.step(
                                    0,
                                    direction,
                                    EditingMotion::DocumentStartOrEnd,
                                );
                                place = content.place(end, direction);
                            }
                            break;
                        },
                    }
                }
                Some(place)
            },
            EditingMotion::LineStartOrEnd => {
                self.place_at_end_of_line(cx, area, &focus, direction)
            },
            _ => {
                let content = Content::new(area, &focus);
                content.target.map(|index| {
                    content.place(content.step(index, direction, motion), direction)
                })
            },
        };
        let Some(new_focus) = new_focus else {
            return;
        };
        if extends {
            let _ = selection.Extend(cx, &new_focus.container, new_focus.offset);
        } else {
            selection.collapse_to_dom_position(cx, &new_focus);
        }
        self.set_caret_column(column.map(|x| Column {
            node: Dom::from_ref(&*new_focus.container),
            offset: new_focus.offset,
            x,
        }));
    }

    /// Where a caret in this text is. Nothing if the text is not shown there, for example because it
    /// is empty, or only a line break at the end of a line.
    fn area_of_caret_in_text(
        &self,
        cx: &mut JSContext,
        text: &CharacterData,
        offset: u32,
    ) -> Option<Rect<Au, CSSPixel>> {
        let offset = Utf16CodeUnits(offset).to_utf32_code_units_in(&text.data());
        let range = RangeAny::new(Some(offset), Some(offset));
        self.window()
            .text_areas_query(cx, text.upcast(), range)
            .last()
            .copied()
    }

    /// Where a caret at this place is, in the viewport. It has no width.
    pub(crate) fn area_of_caret(
        &self,
        cx: &mut JSContext,
        place: &RootedSelectionBoundary,
    ) -> Option<Rect<Au, CSSPixel>> {
        let (node, offset) = match place.container.downcast::<CharacterData>() {
            Some(text) => {
                if let Some(area) = self.area_of_caret_in_text(cx, text, place.offset) {
                    return Some(area);
                }
                let text = text.upcast::<Node>();
                (text.GetParentNode()?, text.index() + 1)
            },
            None => (DomRoot::from_ref(&*place.container), place.offset),
        };

        let edge = |area: &Rect<Au, CSSPixel>, x: Au| {
            Rect::new(
                Point2D::new(x, area.min_y()),
                Size2D::new(Au(0), area.height()),
            )
        };
        if let Some(child) = node.children().nth(offset as usize) {
            if let Some(text) = child.downcast::<Text>() &&
                let Some(area) = self.area_of_caret_in_text(cx, text.upcast(), 0)
            {
                return Some(area);
            }
            if let Some(area) = child.border_boxes(cx).first() {
                return Some(edge(area, area.min_x()));
            }
        }
        if offset > 0 &&
            let Some(child) = node.children().nth(offset as usize - 1)
        {
            if let Some(text) = child.downcast::<Text>() &&
                let Some(area) = self.area_of_caret_in_text(cx, text.upcast(), child.len())
            {
                return Some(area);
            }
            if let Some(area) = child.border_boxes(cx).last() {
                return Some(edge(area, area.max_x()));
            }
        }
        let area = self
            .window()
            .box_area_query(cx, &node, BoxAreaType::Content, false)?;
        Some(edge(&area, area.min_x()))
    }

    /// The place for a caret in `area` that is closest to a point in the viewport.
    pub(crate) fn caret_place_at(
        &self,
        cx: &mut JSContext,
        area: &Node,
        point: Point2D<Au, CSSPixel>,
    ) -> Option<RootedSelectionBoundary> {
        let place = self.window().caret_place_query(cx, area, point)?;
        area.is_inclusive_ancestor_of(&place.container)
            .then_some(place)
    }

    pub(crate) fn place_in_other_line(
        &self,
        cx: &mut JSContext,
        area: &Node,
        place: &RootedSelectionBoundary,
        direction: EditingDirection,
        column: &mut Option<Au>,
    ) -> Option<RootedSelectionBoundary> {
        let caret = self.area_of_caret(cx, place)?;
        let x = *column.get_or_insert_with(|| {
            self.caret_column(&place.container, place.offset)
                .unwrap_or(caret.min_x())
        });
        let bounds = self
            .window()
            .box_area_query(cx, area, BoxAreaType::Border, false)?;
        let step = (caret.height() / 4).max(Au::from_px(2));
        let half = caret.height() / 2;
        let middle = caret.min_y() + half;
        let mut y = middle;
        loop {
            match direction {
                EditingDirection::Forward => y += step,
                EditingDirection::Backward => y -= step,
            }
            if y > bounds.max_y().max(caret.max_y()) + step ||
                y < bounds.min_y().min(caret.min_y()) - step
            {
                return None;
            }
            let Some(new_place) = self.caret_place_at(cx, area, Point2D::new(x, y)) else {
                continue;
            };
            let Some(new_caret) = self.area_of_caret(cx, &new_place) else {
                continue;
            };
            let new_middle = new_caret.min_y() + new_caret.height() / 2;
            let is_other_line = match direction {
                EditingDirection::Forward => new_middle > middle + half,
                EditingDirection::Backward => new_middle < middle - half,
            };
            if is_other_line {
                return Some(new_place);
            }
        }
    }

    pub(crate) fn place_at_end_of_line(
        &self,
        cx: &mut JSContext,
        area: &Node,
        place: &RootedSelectionBoundary,
        direction: EditingDirection,
    ) -> Option<RootedSelectionBoundary> {
        const FAR: Au = Au(1 << 26);
        let caret = self.area_of_caret(cx, place)?;
        let middle = caret.min_y() + caret.height() / 2;
        let x = match direction {
            EditingDirection::Forward => FAR,
            EditingDirection::Backward => -FAR,
        };
        let end = self.caret_place_at(cx, area, Point2D::new(x, middle))?;
        let new_caret = self.area_of_caret(cx, &end)?;
        if direction == EditingDirection::Forward && new_caret.min_y() > middle {
            // The line is broken between words. Behind its last space the next line starts.
            let content = Content::new(area, &end);
            let index = content.previous(content.target?, EditingMotion::Grapheme);
            return Some(content.place(index, EditingDirection::Backward));
        }
        Some(end)
    }

    pub(crate) fn scroll_to_caret(&self, cx: &mut JSContext, selection: &Selection) {
        let Some(focus) = selection.composed_focus_position() else {
            return;
        };
        let Some(element) = focus
            .container
            .inclusive_ancestors(ShadowIncluding::No)
            .find_map(DomRoot::downcast::<Element>)
        else {
            return;
        };
        let mut scrolling_box = element.scrolling_box(cx, ScrollContainerQueryFlags::Inclusive);
        while let Some(current) = scrolling_box {
            let Some(caret) = self.area_of_caret(cx, &focus) else {
                return;
            };
            let nearest =
                || ScrollAxisState::new_always_scroll_position(ScrollLogicalPosition::Nearest);
            let position =
                current.determine_scroll_into_view_position(
                    cx,
                    nearest(),
                    nearest(),
                    caret,
                    [0.; 4],
                );
            if position != current.scroll_position(cx) {
                current.scroll_to(cx, position, ScrollBehavior::Instant);
            }
            scrolling_box = current.parent(cx);
        }
    }

    /// Fires `beforeinput` or `input`. Returns false if the page has prevented it.
    fn fire_input_event(
        &self,
        cx: &mut JSContext,
        host: &Node,
        is_before: bool,
        input: &Input,
        target_range: Option<(RootedSelectionBoundary, RootedSelectionBoundary)>,
    ) -> bool {
        let window = self.window();
        let mut flags = InputEventFlags::BUBBLES;
        if input.is_composing {
            flags |= InputEventFlags::COMPOSING;
        } else if is_before {
            flags |= InputEventFlags::CANCELABLE;
        }
        let name = if is_before {
            atom!("beforeinput")
        } else {
            self.note_edit();
            atom!("input")
        };
        let event = InputEvent::new(
            cx,
            window,
            None,
            name,
            flags,
            Some(window),
            0,
            input.data.clone(),
            DOMString::from_static(input.input_type),
        );
        event.set_data_transfer(input.data_transfer.as_deref());
        if let Some((start, end)) = target_range {
            let range = StaticRange::new(
                cx,
                self,
                &start.container,
                start.offset,
                &end.container,
                end.offset,
            );
            event.set_target_ranges(&[&*range]);
        }
        let event = event.upcast::<Event>();
        event.set_composed(true);
        event.set_trusted(true);
        event.fire(cx, host.upcast())
    }

    /// Fires the event from which React makes its `onBeforeInput`, and which Draft.js needs.
    /// Returns false if the page has prevented it.
    /// <https://w3c.github.io/uievents/#legacy-textevent-events>
    pub(crate) fn fire_text_input_event(
        &self,
        cx: &mut JSContext,
        target: &Node,
        text: &DOMString,
    ) -> bool {
        let window = self.window();
        let event = TextEvent::new_uninitialized(cx, window);
        event.InitTextEvent(
            DOMString::from_static("textInput"),
            true,
            true,
            Some(window),
            text.clone(),
        );
        let event = event.upcast::<Event>();
        event.set_composed(true);
        event.set_trusted(true);
        event.fire(cx, target.upcast())
    }

    fn selected_places(
        &self,
        cx: &mut JSContext,
        selection: &Selection,
    ) -> (RootedSelectionBoundary, RootedSelectionBoundary) {
        let (start, start_offset) = selection.start_boundary(cx);
        let (end, end_offset) = selection.end_boundary(cx);
        (
            RootedSelectionBoundary::new_with_utf16_offset(start, start_offset),
            RootedSelectionBoundary::new_with_utf16_offset(end, end_offset),
        )
    }

    /// The places that an edit is about: what is selected, or what it deletes. Tells also whether
    /// that ends a paragraph, which takes more than removing it.
    fn places_to_edit(
        &self,
        cx: &mut JSContext,
        host: &Node,
        selection: &Selection,
        deletion: Option<Deletion>,
    ) -> (RootedSelectionBoundary, RootedSelectionBoundary, bool) {
        let (start, end) = self.selected_places(cx, selection);
        let Some((direction, motion)) = deletion.filter(|_| start == end) else {
            return (start, end, false);
        };
        // Sanderling: `Content::new` and line-end navigation inspect layout boxes and rendered text.
        self.window().layout_reflow(cx, QueryMsg::BoxTreeQuery);
        if matches!(motion, EditingMotion::Line | EditingMotion::LineStartOrEnd) {
            return match self.place_at_end_of_line(cx, host, &start, direction) {
                Some(place) if direction == EditingDirection::Backward => (place, end, false),
                Some(place) => (start, place, false),
                None => (start, end, false),
            };
        }
        let content = Content::new(host, &start);
        let Some(index) = content.target else {
            return (start, end, false);
        };
        let other = content.step(index, direction, motion);
        if other == index {
            return (start, end, false);
        }
        let range = index.min(other)..index.max(other);
        let ends_paragraph = content.characters[range.clone()]
            .iter()
            .any(|character| character.character == '\n' || character.character == OBJECT);
        (
            content.boundary(content.characters[range.start].before),
            content.boundary(content.characters[range.end - 1].after),
            ends_paragraph,
        )
    }

    /// Does what a person has asked for by a key or a menu, unless the page prevents it. Returns
    /// false outside of editable content.
    pub(crate) fn edit(
        &self,
        cx: &mut JSContext,
        command: CommandName,
        text: DOMString,
        input: Input,
        deletion: Option<Deletion>,
    ) -> bool {
        let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) else {
            return false;
        };
        let (start, end, _) = self.places_to_edit(cx, &host, &selection, deletion);
        if !self.fire_input_event(cx, &host, true, &input, Some((start, end))) {
            return true;
        }

        if command == CommandName::InsertText && !self.fire_text_input_event(cx, &host, &text) {
            return true;
        }

        // The page may have changed anything.
        let Some(host) = self.selected_editing_host() else {
            return true;
        };
        self.apply_edit(cx, &host, &selection, command, text, &input, deletion);
        true
    }

    #[expect(clippy::too_many_arguments)]
    fn apply_edit(
        &self,
        cx: &mut JSContext,
        host: &Node,
        selection: &Selection,
        command: CommandName,
        text: DOMString,
        input: &Input,
        deletion: Option<Deletion>,
    ) {
        self.start_recording_edit(host, selection);
        if deletion.is_some() {
            let (start, end, ends_paragraph) =
                self.places_to_edit(cx, host, selection, deletion);
            if !ends_paragraph && start != end {
                selection.set_anchor_and_focus(cx, &start, &end);
            }
        }
        self.set_person_typing(true);
        let has_changed = self
            .enabled_selection(cx, command)
            .is_some_and(|selection| command.execute(cx, self, &selection, text));
        self.set_person_typing(false);
        self.stop_recording_edit(selection, is_typing(input.input_type));
        if !has_changed {
            return;
        }
        self.fire_input_event(cx, host, false, input, None);
        self.scroll_to_caret(cx, selection);
    }

    /// Fires `beforeinput` for something that is then done by [`Self::apply_prepared_edit`].
    /// Returns false if the page has prevented it.
    pub(crate) fn prepare_edit(&self, cx: &mut JSContext, input: &Input) -> bool {
        let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) else {
            return false;
        };
        let places = self.selected_places(cx, &selection);
        self.fire_input_event(cx, &host, true, input, Some(places))
    }

    pub(crate) fn apply_prepared_edit(
        &self,
        cx: &mut JSContext,
        command: CommandName,
        text: DOMString,
        input: &Input,
    ) {
        if let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) {
            self.apply_edit(cx, &host, &selection, command, text, input, None);
        }
    }

    /// Fires the `input` event for a change that is not made by a command.
    pub(crate) fn fire_input_event_after(&self, cx: &mut JSContext, host: &Node, input: &Input) {
        self.fire_input_event(cx, host, false, input, None);
    }

    pub(crate) fn fire_input_event_before(
        &self,
        cx: &mut JSContext,
        host: &Node,
        input: &Input,
    ) -> bool {
        self.fire_input_event(cx, host, true, input, None)
    }

    /// Shows what an input method has so far in place of what it had before.
    pub(crate) fn compose(&self, cx: &mut JSContext, text: &str, is_finished: bool) -> bool {
        let (Some(host), Some(selection)) = (self.selected_editing_host(), self.selection()) else {
            return false;
        };
        let previous = self.take_composition();
        if let Some((node, start, end)) = previous.filter(|(node, _, end)| {
            node.is_connected() && host.is_inclusive_ancestor_of(node) && node.len() >= *end
        }) {
            selection.set_anchor_and_focus(
                cx,
                &RootedSelectionBoundary::new_with_utf16_offset(node.clone(), start),
                &RootedSelectionBoundary::new_with_utf16_offset(node, end),
            );
        }
        if text.is_empty() && selection.collapsed() {
            return true;
        }

        let input = Input {
            is_composing: true,
            ..Input::new("insertCompositionText", Some(text))
        };
        let places = self.selected_places(cx, &selection);
        self.fire_input_event(cx, &host, true, &input, Some(places));
        // React waits for this at the end of a composition.
        if is_finished && !text.is_empty() {
            self.fire_text_input_event(cx, &host, &DOMString::from(text));
        }
        let Some(host) = self.selected_editing_host() else {
            return true;
        };
        let command = if text.is_empty() {
            CommandName::Delete
        } else {
            CommandName::InsertText
        };
        self.apply_edit(
            cx,
            &host,
            &selection,
            command,
            DOMString::from(text),
            &input,
            None,
        );

        let length = text.encode_utf16().count() as u32;
        if !is_finished &&
            length > 0 &&
            let Some(focus) = selection.composed_focus_position() &&
            focus.container.is::<Text>() &&
            focus.offset >= length
        {
            self.set_composition(Some(Composition {
                node: Dom::from_ref(&*focus.container),
                start: focus.offset - length,
                end: focus.offset,
            }));
        }
        true
    }

    /// Non-standard, but what Chromium has. Editors use it to find where a click was.
    pub(crate) fn caret_from_point(
        &self,
        cx: &mut JSContext,
        point: UntypedPoint2D<f32>,
    ) -> Option<RootedSelectionBoundary> {
        let point = Point2D::new(point.x, point.y);
        let result = self.window().hit_test_from_point_in_viewport(
            cx,
            layout_api::HitTestFlags::IncludeDomPosition,
            point,
        )?;
        if let Some(host) = result.node.editing_host_of() &&
            let Some(place) = self.caret_place_at(cx, &host, point.map(Au::from_f32_px))
        {
            return Some(place);
        }
        Some(
            result
                .dom_position_for_selection
                .unwrap_or_else(|| RootedSelectionBoundary::start_of(&result.node)),
        )
    }
}

impl CharacterData {
    /// The parts of the viewport that a part of this text takes.
    pub(crate) fn areas_of_range(
        &self,
        cx: &mut JSContext,
        start: u32,
        end: u32,
    ) -> Vec<Rect<Au, CSSPixel>> {
        let range = {
            let data = self.data();
            RangeAny::new(
                Some(Utf16CodeUnits(start).to_utf32_code_units_in(&data)),
                Some(Utf16CodeUnits(end).to_utf32_code_units_in(&data)),
            )
        };
        let node = self.upcast::<Node>();
        node.owner_window().text_areas_query(cx, node, range)
    }
}
