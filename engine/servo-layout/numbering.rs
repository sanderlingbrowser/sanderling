/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: CSS counters, the numbers of lists, and how deep quotes are nested.
//!
//! What a counter says depends on everything before it in the document, while boxes are made in
//! parallel and only where something has changed. So the texts are found beforehand, in a walk
//! through the whole document, and boxes are made anew where a text has become another one. Without
//! numbers in the document, and when no box changes, there is no walk.

#![expect(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use layout_api::{LayoutDamage, LayoutElement, LayoutNode, PseudoElementChain};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use script::layout_dom::{ServoLayoutElement, ServoLayoutNode};
use style::counter_style::CounterStyle;
use style::data::ElementStyles;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::selector_parser::{PseudoElement, RestyleDamage};
use style::values::computed::Contain;
use style::values::generics::counters::{Content, ContentItem};
use style::values::specified::Quotes;
use stylo_atoms::Atom;
use web_atoms::{LocalName, local_name, ns};

use crate::container_queries::children_await_layout;
use crate::context::LayoutContext;
use crate::dom_traversal::NodeAndStyleInfo;
use crate::has_selector::mark_way_to;
use crate::lists::{CounterRules, counter_text, marker_string};
use crate::quotes::quotes_for_lang;

/// The texts of counters and quotes in the `content` of a pseudo-element, in their order, or the
/// text of the marker of a list item.
type Texts = Box<[Box<str>]>;

/// All these texts of a document.
#[derive(Default)]
pub(crate) struct Numbering(FxHashMap<(OpaqueNode, PseudoElementChain), Texts>);

/// What a layout knows about numbers.
#[derive(Default)]
pub(crate) struct CurrentNumbering {
    /// Whether some element has a number or a quote.
    pub has_numbers: AtomicBool,
    /// Whether boxes come, go or change.
    pub has_box_changes: AtomicBool,
    current: RwLock<Arc<Numbering>>,
}

fn is_bullet(style: &CounterStyle) -> bool {
    match style {
        CounterStyle::None | CounterStyle::String(..) => true,
        CounterStyle::Name(name) => matches!(
            &*name.0,
            "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed"
        ),
        CounterStyle::Symbols { .. } => false,
    }
}

fn is_list_item(style: &ComputedValues) -> bool {
    style.get_box().display.is_list_item()
}

impl CurrentNumbering {
    pub(crate) fn new(numbering: Arc<Numbering>) -> Self {
        Self {
            current: RwLock::new(numbering),
            ..Default::default()
        }
    }

    /// Looks at an element that has just got its style.
    pub(crate) fn note_element(&self, styles: &ElementStyles, damage: RestyleDamage) {
        if LayoutDamage::from(damage).intersects(
            LayoutDamage::BoxDamage.difference(LayoutDamage::Relayout)
        ) {
            self.has_box_changes.store(true, Ordering::Relaxed);
        }
        if self.has_numbers.load(Ordering::Relaxed) {
            return;
        }
        let Some(primary) = styles.get_primary() else {
            return;
        };
        let counters = primary.get_counters();
        let has_numbers = (is_list_item(primary) &&
            !is_bullet(&primary.get_list().list_style_type.0)) ||
            !counters.counter_increment.is_empty() ||
            !counters.counter_reset.is_empty() ||
            !counters.counter_set.is_empty() ||
            [PseudoElement::Before, PseudoElement::After]
                .iter()
                .filter_map(|pseudo| styles.pseudos.get(pseudo))
                .any(|style| has_generated_text(style));
        if has_numbers {
            self.has_numbers.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn text(&self, node: ServoLayoutNode<'_>, index: usize) -> Option<String> {
        let key = (node.opaque(), node.pseudo_element_chain());
        let current = self.current.read();
        current.0.get(&key)?.get(index).map(|text| text.to_string())
    }

    /// Finds all texts, and says whether some are other ones than before. The elements they belong
    /// to are marked for new boxes then, and so is the way to them.
    pub(crate) fn update(
        &self,
        context: &LayoutContext,
        root: ServoLayoutNode<'_>,
    ) -> (Arc<Numbering>, bool) {
        let old = self.current.read().clone();
        let mut walk = Walk::new(context, old.clone(), Vec::new());
        walk.visit(root, 0);
        if !walk.reversed.is_empty() {
            // Counters that count down begin with what their elements add up to, which is known
            // only now.
            let starts = walk.reversed.iter().map(ReversedCounter::start).collect();
            walk = Walk::new(context, old, starts);
            walk.visit(root, 0);
        }
        for element in &walk.changed {
            element
                .element_data_mut()
                .damage
                .insert(RestyleDamage::reconstruct());
            mark_way_to(unsafe { element.dangerous_style_element() });
        }
        let new = Arc::new(walk.new);
        *self.current.write() = new.clone();
        (new, !walk.changed.is_empty())
    }
}

/// Whether `content` has something in it that depends on what is before it.
fn has_generated_text(style: &ComputedValues) -> bool {
    let Content::Items(items) = &style.get_counters().content else {
        return false;
    };
    items.items.iter().any(|item| {
        !matches!(item, ContentItem::String(..) | ContentItem::Image(..))
    })
}

struct Counter {
    name: Atom,
    value: i32,
    /// How deep the element is that made the counter. It lasts as long as the parent of that one.
    depth: usize,
    step: i32,
    /// Its place in `Walk::reversed`, if it is a reversed one without a value to begin with.
    reversed: Option<usize>,
}

/// What finds the first value of a reversed counter.
///
/// <https://drafts.csswg.org/css-lists-3/#instantiating-counters>
#[derive(Default)]
struct ReversedCounter {
    sum: i32,
    last_increment_negated: i32,
    /// Whether an element has set the counter. What comes after it does not matter.
    is_set: bool,
}

impl ReversedCounter {
    fn start(&self) -> i32 {
        self.sum.saturating_add(self.last_increment_negated)
    }
}

struct Walk<'a, 'dom> {
    context: &'a LayoutContext<'a>,
    old: Arc<Numbering>,
    new: Numbering,
    /// All counters that are in scope, the innermost ones last.
    counters: Vec<Counter>,
    quote_depth: usize,
    /// Which of them the element that is visited can change: with style containment, only those made
    /// in it. <https://drafts.csswg.org/css-contain-2/#containment-style>
    first_to_change: usize,
    changed: Vec<ServoLayoutElement<'dom>>,
    /// The reversed counters that say no first value, in the order in which they are made.
    reversed: Vec<ReversedCounter>,
    /// Their first values, once they are known.
    reversed_starts: Vec<i32>,
}

impl<'a, 'dom> Walk<'a, 'dom> {
    fn new(context: &'a LayoutContext<'a>, old: Arc<Numbering>, reversed_starts: Vec<i32>) -> Self {
        Self {
            context,
            old,
            new: Numbering::default(),
            counters: Vec::new(),
            quote_depth: 0,
            first_to_change: 0,
            changed: Vec::new(),
            reversed: Vec::new(),
            reversed_starts,
        }
    }

    fn visit(&mut self, node: ServoLayoutNode<'dom>, depth: usize) {
        let Some(element) = node.as_element() else {
            return;
        };
        let style = {
            let data = element.element_data();
            match data.styles.get_primary() {
                Some(style) if !style.get_box().display.is_none() => style.clone(),
                _ => return,
            }
        };
        // An element without a box does not count, and its children count like its siblings.
        let has_box = !style.get_box().display.is_contents();
        let child_depth = depth + usize::from(has_box);
        if has_box {
            self.count(&style, Some(element), depth);
        }

        let outside = style
            .used_containment()
            .contains(Contain::STYLE)
            .then(|| (self.first_to_change, self.quote_depth));
        let info = NodeAndStyleInfo::new(node, style);
        self.visit_marker(&info, element, depth);
        if outside.is_some() {
            self.first_to_change = self.counters.len();
        }
        self.visit_pseudo(&info, element, PseudoElement::Before, child_depth);
        if !children_await_layout(node) {
            for child in node.flat_tree_children() {
                self.visit(child, child_depth);
            }
        }
        self.visit_pseudo(&info, element, PseudoElement::After, child_depth);
        if let Some((first_to_change, quote_depth)) = outside {
            self.counters.truncate(self.first_to_change);
            self.first_to_change = first_to_change;
            self.quote_depth = quote_depth;
        }
        let still_in_scope = self
            .counters
            .iter()
            .rposition(|counter| counter.depth <= depth)
            .map_or(0, |index| index + 1);
        self.counters.truncate(still_in_scope);
    }

    /// Does what an element's or pseudo-element's style says about counters.
    fn count(
        &mut self,
        style: &ComputedValues,
        element: Option<ServoLayoutElement<'dom>>,
        depth: usize,
    ) {
        let counters = style.get_counters();
        let number_of = |element: ServoLayoutElement<'dom>, name: LocalName| {
            element
                .attribute_as_str(&ns!(), &name)
                .and_then(|value| value.trim().parse::<i32>().ok())
        };
        let list_item = Atom::from("list-item");

        let mut has_reset_list = false;
        for pair in counters.counter_reset.iter() {
            has_reset_list |= pair.name.0 == list_item;
            if pair.is_reversed && pair.value == i32::MIN {
                self.reset_reversed(pair.name.0.clone(), depth);
                continue;
            }
            let step = if pair.is_reversed { -1 } else { 1 };
            self.reset(pair.name.0.clone(), pair.value, step, depth);
        }
        // Whatever a page says about other counters, lists begin anew.
        if let Some(element) = element.filter(|_| !has_reset_list) {
            let name = element.local_name();
            if *name == local_name!("ol") {
                let is_reversed = element
                    .attribute_as_str(&ns!(), &local_name!("reversed"))
                    .is_some();
                let start = number_of(element, local_name!("start"));
                if is_reversed {
                    match start {
                        Some(start) => {
                            self.reset(list_item.clone(), start.saturating_add(1), -1, depth)
                        },
                        None => self.reset_reversed(list_item.clone(), depth),
                    }
                } else {
                    let before = start.unwrap_or(1).saturating_sub(1);
                    self.reset(list_item.clone(), before, 1, depth);
                }
            } else if *name == local_name!("ul") || *name == local_name!("menu") {
                self.reset(list_item.clone(), 0, 1, depth);
            }
        }

        // A page's own `counter-set` comes before the attribute.
        let item_value = element
            .filter(|element| *element.local_name() == local_name!("li"))
            .and_then(|element| number_of(element, local_name!("value")))
            .filter(|_| !counters.counter_set.iter().any(|pair| pair.name.0 == list_item));
        let is_set = |name: &Atom| {
            counters.counter_set.iter().any(|pair| pair.name.0 == *name) ||
                (item_value.is_some() && *name == list_item)
        };

        let mut has_counted_item = false;
        for pair in counters.counter_increment.iter() {
            has_counted_item |= pair.name.0 == list_item;
            self.increment(&pair.name.0, Some(pair.value), is_set(&pair.name.0), depth);
        }
        if is_list_item(style) && !has_counted_item {
            self.increment(&list_item, None, is_set(&list_item), depth);
        }

        for pair in counters.counter_set.iter() {
            self.set(&pair.name.0, pair.value, depth);
        }
        if let Some(value) = item_value {
            self.set(&list_item, value, depth);
        }
    }

    /// Adds something to a counter, or its own step. `is_set` says whether the same element sets
    /// the counter afterwards.
    fn increment(&mut self, name: &Atom, increment: Option<i32>, is_set: bool, depth: usize) {
        let counter = self.counter_to_change(name, depth);
        let increment = increment.unwrap_or(counter.step);
        // What would be too large leaves the counter as it is.
        counter.value = counter.value.checked_add(increment).unwrap_or(counter.value);
        if let Some(index) = counter.reversed {
            let reversed = &mut self.reversed[index];
            if !reversed.is_set && increment != 0 {
                let negated = increment.saturating_neg();
                reversed.last_increment_negated = negated;
                if !is_set {
                    reversed.sum = reversed.sum.saturating_add(negated);
                }
            }
        }
    }

    fn set(&mut self, name: &Atom, value: i32, depth: usize) {
        let counter = self.counter_to_change(name, depth);
        counter.value = value;
        if let Some(index) = counter.reversed {
            let reversed = &mut self.reversed[index];
            if !reversed.is_set {
                reversed.sum = reversed.sum.saturating_add(value);
                reversed.is_set = true;
            }
        }
    }

    /// Makes a counter that counts down, and says nothing about where it begins.
    fn reset_reversed(&mut self, name: Atom, depth: usize) {
        let index = self.reversed.len();
        self.reversed.push(ReversedCounter::default());
        let start = self.reversed_starts.get(index).copied().unwrap_or_default();
        self.reset(name, start, -1, depth);
        if let Some(counter) = self.counters.last_mut() {
            counter.reversed = Some(index);
        }
    }

    /// Makes a counter, which takes the place of one that a sibling has made.
    fn reset(&mut self, name: Atom, value: i32, step: i32, depth: usize) {
        let mut index = 0;
        let first_to_change = self.first_to_change;
        self.counters.retain(|counter| {
            index += 1;
            index <= first_to_change || counter.depth != depth || counter.name != name
        });
        self.counters.push(Counter {
            name,
            value,
            depth,
            step,
            reversed: None,
        });
    }

    /// The innermost counter with a name. If there is none, it is made.
    fn counter(&mut self, name: &Atom, depth: usize) -> &mut Counter {
        self.counter_from(0, name, depth)
    }

    /// The same, but not one that is outside of an element with style containment.
    fn counter_to_change(&mut self, name: &Atom, depth: usize) -> &mut Counter {
        self.counter_from(self.first_to_change, name, depth)
    }

    fn counter_from(&mut self, first: usize, name: &Atom, depth: usize) -> &mut Counter {
        let index = self.counters[first..]
            .iter()
            .rposition(|counter| counter.name == *name)
            .map(|index| first + index)
            .unwrap_or_else(|| {
                self.counters.push(Counter {
                    name: name.clone(),
                    value: 0,
                    depth,
                    step: 1,
                    reversed: None,
                });
                self.counters.len() - 1
            });
        &mut self.counters[index]
    }

    fn visit_marker(
        &mut self,
        info: &NodeAndStyleInfo<'dom>,
        element: ServoLayoutElement<'dom>,
        depth: usize,
    ) {
        if !is_list_item(&info.style) {
            return;
        }
        let Some(marker) = info.with_pseudo_element(self.context, PseudoElement::Marker) else {
            return;
        };
        match &marker.style.get_counters().content {
            Content::None => {},
            Content::Normal => {
                let list_style = &marker.style.get_list().list_style_type;
                if is_bullet(&list_style.0) {
                    return;
                }
                let value = self.counter(&Atom::from("list-item"), depth).value;
                if let Some(text) = marker_string(&CounterRules::new(self.context), list_style, value) {
                    self.add(&marker, element, Box::new([text.into()]));
                }
            },
            Content::Items(_) => {
                self.count(&marker.style, None, depth + 1);
                self.visit_content(&marker, element, depth + 1);
            },
        }
    }

    fn visit_pseudo(
        &mut self,
        info: &NodeAndStyleInfo<'dom>,
        element: ServoLayoutElement<'dom>,
        pseudo: PseudoElement,
        depth: usize,
    ) {
        let Some(pseudo) = info.with_pseudo_element(self.context, pseudo) else {
            return;
        };
        if pseudo.style.ineffective_content_property() ||
            pseudo.style.get_box().display.is_none()
        {
            return;
        }
        self.count(&pseudo.style, None, depth);
        self.visit_marker(&pseudo, element, depth);
        self.visit_content(&pseudo, element, depth);
    }

    fn visit_content(
        &mut self,
        info: &NodeAndStyleInfo<'dom>,
        element: ServoLayoutElement<'dom>,
        depth: usize,
    ) {
        let Content::Items(items) = &info.style.get_counters().content else {
            return;
        };
        let mut texts: Vec<Box<str>> = Vec::new();
        for item in items.items.iter().take(items.alt_start) {
            match item {
                ContentItem::Counter(name, style) => {
                    let value = self.counter(&name.0, depth).value;
                    let rules = CounterRules::new(self.context);
                    texts.push(counter_text(&rules, style, value).into());
                },
                ContentItem::Counters(name, separator, style) => {
                    self.counter(&name.0, depth);
                    let rules = CounterRules::new(self.context);
                    let values: Vec<_> = self
                        .counters
                        .iter()
                        .filter(|counter| counter.name == name.0)
                        .map(|counter| counter_text(&rules, style, counter.value))
                        .collect();
                    texts.push(values.join(separator).into());
                },
                ContentItem::OpenQuote => {
                    texts.push(quote(&info.style, self.quote_depth, true).into());
                    self.quote_depth += 1;
                },
                ContentItem::CloseQuote => {
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        texts.push(quote(&info.style, self.quote_depth, false).into());
                    } else {
                        texts.push("".into());
                    }
                },
                ContentItem::NoOpenQuote => self.quote_depth += 1,
                ContentItem::NoCloseQuote => {
                    self.quote_depth = self.quote_depth.saturating_sub(1);
                },
                ContentItem::String(..) | ContentItem::Image(..) => {},
            }
        }
        if !texts.is_empty() {
            self.add(info, element, texts.into());
        }
    }

    fn add(
        &mut self,
        info: &NodeAndStyleInfo<'dom>,
        element: ServoLayoutElement<'dom>,
        texts: Texts,
    ) {
        let key = (info.node.opaque(), info.pseudo_element_chain());
        // Without a text from before, this element or its style is new, and so are its boxes.
        if self.old.0.get(&key).is_some_and(|old| *old != texts) {
            self.changed.push(element);
        }
        self.new.0.insert(key, texts);
    }
}

pub(crate) fn quote(style: &ComputedValues, depth: usize, is_opening: bool) -> String {
    match &style.get_list().quotes {
        Quotes::QuoteList(list) => {
            let Some(pair) = list.0.get(depth).or(list.0.last()) else {
                return String::new();
            };
            if is_opening {
                pair.opening.to_string()
            } else {
                pair.closing.to_string()
            }
        },
        Quotes::Auto => {
            let pair = quotes_for_lang(style.get_font()._x_lang.0.as_ref(), depth);
            if is_opening {
                pair.opening.to_string()
            } else {
                pair.closing.to_string()
            }
        },
    }
}
