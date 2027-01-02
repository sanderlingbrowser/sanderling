/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: The HTML of what the user copies, for programs that take text with its formats.
//!
//! It has the elements that say what a part is, such as lists, headings and links, and in `style`
//! what looks different from the text around the selection. So a text from a dark page does not
//! become a white one in a letter.

use html5ever::{local_name, ns};
use js::context::JSContext;
use script_bindings::inheritance::Castable;
use style::values::specified::box_::DisplayOutside;
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId};

use crate::dom::bindings::codegen::Bindings::CharacterDataBinding::CharacterDataMethods;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::characterdata::CharacterData;
use crate::dom::clipboard::clean_html::{BLOCKS, EMPTY, For, GONE, KNOWN, escape, whole_address};
use crate::dom::element::Element;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::range::Range;
use crate::dom::selection::{Selection, UsedUserSelect};
use crate::dom::text::Text;

/// What is told of an element if it is not as around it.
const PROPERTIES: [(LonghandId, &str); 9] = [
    (LonghandId::FontWeight, "font-weight"),
    (LonghandId::FontStyle, "font-style"),
    (LonghandId::TextDecorationLine, "text-decoration"),
    (LonghandId::WhiteSpaceCollapse, "white-space-collapse"),
    (LonghandId::BackgroundColor, "background-color"),
    (LonghandId::Color, "color"),
    (LonghandId::FontSize, "font-size"),
    (LonghandId::FontFamily, "font-family"),
    (LonghandId::TextAlign, "text-align"),
];
/// The first of them are also told if all that is selected has them.
const TOLD_ALWAYS: usize = 4;

/// Attributes that say something outside of the page.
const ATTRIBUTES: &[&str] = &[
    "alt", "colspan", "datetime", "dir", "height", "lang", "reversed", "rowspan", "scope", "start",
    "title", "value", "width",
];

type Look = [String; PROPERTIES.len()];

fn look(style: &ComputedValues) -> Look {
    PROPERTIES.map(|(property, _)| {
        let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(property));
        // Items of lists say it in the other way.
        let is_usual = property == LonghandId::TextAlign &&
            value == if style.writing_mode.is_bidi_ltr() { "left" } else { "right" };
        if is_usual { "start".into() } else { value }
    })
}

/// What an element looks like without any style of the page, in something that looks like `around`.
fn expected_look(name: &str, around: &Look) -> Look {
    let mut look = around.clone();
    match name {
        "b" | "strong" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => look[0] = "700".into(),
        "i" | "em" | "cite" | "var" | "dfn" | "address" => look[1] = "italic".into(),
        "pre" => look[3] = "preserve".into(),
        _ => {},
    }
    look[2] = match name {
        "a" | "u" | "ins" => "underline",
        "s" | "strike" | "del" => "line-through",
        _ => "none",
    }
    .into();
    look[4] = "rgba(0, 0, 0, 0)".into();
    look
}

/// Adds one property to a `style`. Few programs know the newer one for spaces.
fn tell(place: usize, value: &str, told: &mut String) {
    let (property, value) = match (PROPERTIES[place].1, value) {
        ("white-space-collapse", "collapse") => ("white-space", "normal"),
        ("white-space-collapse", "preserve-breaks") => ("white-space", "pre-line"),
        ("white-space-collapse", _) => ("white-space", "pre-wrap"),
        other => other,
    };
    told.push_str(&format!("{property}: {value}; "));
}

/// What an element is called in the HTML, and the `style` that it needs.
fn tag(element: &Element, style: &ComputedValues, around: &Look) -> (Option<String>, String) {
    let name = &**element.local_name();
    let display = style.get_box().display;
    let is_known = KNOWN.contains(&name) && name != "span" && name != "font";
    let name = if is_known {
        name
    } else if display.outside() == DisplayOutside::Inline || display.is_contents() {
        "span"
    } else {
        "div"
    };
    let look = look(style);
    let expected = expected_look(name, around);
    let mut told = String::new();
    for (place, (_, property)) in PROPERTIES.iter().enumerate() {
        let is_expected = look[place] == expected[place] || match *property {
            // Each program has its own look for these.
            "color" => name == "a",
            "font-size" => matches!(
                name,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "sub" | "sup" | "small" | "big" | "code"
                    | "pre" | "kbd" | "samp" | "tt"
            ),
            "font-family" => matches!(name, "code" | "pre" | "kbd" | "samp" | "tt"),
            "text-align" => !BLOCKS.contains(&name) || name == "th" || name == "center",
            _ => false,
        };
        if !is_expected {
            tell(place, &look[place], &mut told);
        }
    }
    told.truncate(told.trim_end().len());
    // Fields and the like have nothing inside that goes along.
    let is_empty = !is_known && element.upcast::<Node>().GetFirstChild().is_none();
    let is_needed = !is_empty && (name != "span" || !told.is_empty());
    (is_needed.then(|| name.to_owned()), told)
}

/// The place where the HTML begins: the block around the selection, or what is around a list, a
/// table or a whole heading, so that they are in it.
fn find_root(range: &Range, text: &str) -> Option<DomRoot<Node>> {
    const BELONGS_TO_PARENT: &[&str] = &[
        "ul", "ol", "dl", "table", "thead", "tbody", "tfoot", "tr", "pre",
    ];
    const IF_WHOLE: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "li"];
    let name = |node: &Node| -> String {
        node.downcast::<Element>()
            .map(|element| element.local_name().to_string())
            .unwrap_or_default()
    };
    let is_block = |node: &Node| {
        node.downcast::<Element>()
            .and_then(Element::style_without_reflow)
            .is_some_and(|style| {
                let display = style.get_box().display;
                !display.is_inline_flow() && !display.is_contents()
            })
    };
    let mut root = range
        .CommonAncestorContainer()
        .inclusive_ancestors(ShadowIncluding::No)
        .find(|node| is_block(node))?;
    let letters = |text: &str| -> usize { text.chars().filter(|c| !c.is_whitespace()).count() };
    while let Some(parent) = root.GetParentNode().filter(|parent| parent.is::<Element>()) {
        let name = name(&root);
        let is_whole = || letters(&root.descendant_text_content().str()) == letters(text);
        if BELONGS_TO_PARENT.contains(&&*name) || IF_WHOLE.contains(&&*name) && is_whole() {
            root = parent;
        } else {
            break;
        }
    }
    Some(root)
}

/// The next node in the tree that is not in `node`.
fn next_after(node: &Node, root: &Node) -> Option<DomRoot<Node>> {
    let mut node = DomRoot::from_ref(node);
    loop {
        if &*node == root {
            return None;
        }
        if let Some(next) = node.GetNextSibling() {
            return Some(next);
        }
        node = node.GetParentNode()?;
    }
}

/// Returns the selection with its formats, if there are any. `text` is the same without them.
pub(crate) fn copied_html(
    cx: &mut JSContext,
    selection: &Selection,
    text: &str,
) -> Option<String> {
    let range = selection.active_range(cx)?;
    // All styles are fresh after this, also for `style_without_reflow`.
    let document = range.start_container().owner_document();
    document.GetDocumentElement()?.style(cx)?;
    let root = find_root(&range, text)?;
    let (start, end) = (range.start_container(), range.end_container());
    let (from, to) = (range.start_offset(), range.end_offset());
    // The first node that is at least in part in the selection, and the first one behind it.
    let first = if start.is::<CharacterData>() {
        start.clone()
    } else {
        match start.children().nth(from as usize) {
            Some(child) => child,
            None => next_after(&start, &root)?,
        }
    };
    let behind = if end.is::<CharacterData>() {
        next_after(&end, &root)
    } else {
        match end.children().nth(to as usize) {
            Some(child) => Some(child),
            None => next_after(&end, &root),
        }
    };
    let to_first: Vec<DomRoot<Node>> = first.inclusive_ancestors(ShadowIncluding::No).collect();

    let base = For::Writing(document.base_url());
    let plain = ["400", "normal", "none", "collapse"];
    let root_look = look(&*root.downcast::<Element>()?.style(cx)?);
    let mut around = root_look.clone();
    for (place, value) in plain.iter().enumerate() {
        around[place] = (*value).into();
    }
    let mut html = String::new();
    // What is open, with its end and what it looks like.
    let mut open: Vec<(DomRoot<Node>, Option<String>, Look)> = vec![];
    let mut has_begun = false;
    let mut has_formats = false;
    let mut has_block = false;
    let mut letters = 0;
    let no_gc = cx.no_gc();
    let mut user_select_cache = Default::default();

    let mut next = root.GetFirstChild();
    while let Some(node) = next {
        if behind.as_ref() == Some(&node) {
            break;
        }
        let is_on_the_way = !has_begun && to_first.contains(&node);
        has_begun |= node == first;
        let mut goes_in = false;
        if has_begun || is_on_the_way {
            if node.is::<Text>() &&
                node.used_user_select(no_gc, &mut user_select_cache) != UsedUserSelect::None &&
                let Some(characters) = node.downcast::<CharacterData>()
            {
                let length = characters.Length();
                let begin = if node == start { from.min(length) } else { 0 };
                let finish = if node == end { to.min(length) } else { length };
                if let Ok(part) = characters.SubstringData(begin, finish.saturating_sub(begin)) {
                    let part = part.str();
                    letters += part.chars().filter(|c| !c.is_whitespace()).count();
                    escape(&part, false, &mut html);
                }
            } else if let Some(element) = node.downcast::<Element>() &&
                *element.namespace() == ns!(html) &&
                !GONE.contains(&&**element.local_name()) &&
                let Some(style) = element.style_without_reflow() &&
                !style.get_box().display.is_none()
            {
                let look_around = open.last().map_or(&around, |(_, _, look)| look);
                let (name, told) = tag(element, &style, look_around);
                let mut now = look(&style);
                // These are not inherited, so that what is in the element would seem to end them.
                now[2] = "none".into();
                if let Some(name) = &name {
                    has_formats |= name != "div" && name != "br" && name != "p" || !told.is_empty();
                    has_block |= BLOCKS.contains(&&**name);
                    begin(element, name, &told, &base, &mut html);
                }
                let is_empty = name.as_ref().is_some_and(|name| EMPTY.contains(&&**name));
                goes_in = !is_empty && node.GetFirstChild().is_some();
                let end = name.filter(|_| !is_empty);
                if goes_in {
                    open.push((node.clone(), end, now));
                } else if let Some(name) = end {
                    html.push_str(&format!("</{name}>"));
                }
            }
        }
        next = if goes_in {
            node.GetFirstChild()
        } else {
            next_after(&node, &root)
        };
        // All that the next one is not in ends here.
        let parent = next.as_ref().and_then(|next| next.GetParentNode());
        while let Some((node, _, _)) = open.last() {
            if parent.as_ref() == Some(node) {
                break;
            }
            if let Some((_, Some(name), _)) = open.pop() {
                html.push_str(&format!("</{name}>"));
            }
        }
    }
    while let Some((_, name, _)) = open.pop() {
        if let Some(name) = name {
            html.push_str(&format!("</{name}>"));
        }
    }

    // What the block around it gives all of it.
    let mut told = String::new();
    for place in 0..TOLD_ALWAYS {
        if root_look[place] != around[place] {
            tell(place, &root_look[place], &mut told);
        }
    }
    if !told.is_empty() {
        has_formats = true;
        let name = if has_block { "div" } else { "span" };
        let mut whole = format!("<{name} style=\"");
        escape(told.trim_end(), true, &mut whole);
        whole.push_str("\">");
        whole.push_str(&html);
        whole.push_str(&format!("</{name}>"));
        html = whole;
    }

    // Parts of a page can be in shadow trees. A text without formats is better than half of one.
    let wanted = text.chars().filter(|c| !c.is_whitespace()).count();
    (has_formats && letters >= wanted).then_some(html)
}

fn begin(element: &Element, name: &str, told: &str, base: &For, html: &mut String) {
    html.push('<');
    html.push_str(name);
    for attribute in element.attrs().borrow().iter() {
        if *attribute.namespace() != ns!() {
            continue;
        }
        let value = attribute.value();
        let own = &**attribute.local_name();
        let value = match (name, own) {
            ("a", "href") => {
                whole_address(&value, base, &["http", "https", "mailto", "tel", "sms"])
            },
            ("img", "src") => whole_address(&value, base, &["http", "https", "data"]),
            // That of a field can be a password, whatever the field is called here.
            (_, "value") if element.local_name() != &local_name!("li") => None,
            _ => ATTRIBUTES.contains(&own).then(|| (**value).to_owned()),
        };
        if let Some(value) = value {
            html.push(' ');
            html.push_str(own);
            html.push_str("=\"");
            escape(&value, true, html);
            html.push('"');
        }
    }
    if !told.is_empty() {
        html.push_str(" style=\"");
        escape(told, true, html);
        html.push('"');
    }
    html.push('>');
}
