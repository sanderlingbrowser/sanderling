/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: HTML that a page writes to the clipboard, without scripts and all else that could do
//! something where the user pastes it. Other browsers do the same. And HTML that the user pastes into
//! a page, for which less is taken over: it can come from anywhere, and goes into a page where they
//! are signed in.
//!
//! The HTML is parsed as a page without scripts, and only what is known to be harmless is written
//! again. Nothing is taken over as text, so it does not matter if another program reads broken HTML
//! differently.

use std::borrow::Cow;

use html5ever::{Namespace, local_name, ns};
use js::context::JSContext;
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::document::{Document, HasBrowsingContext, IsHTMLDocument};
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::servoparser::ServoParser;
use crate::dom::text::Text;
use crate::dom::window::Window;
use crate::event_loop::document_loader::DocumentLoader;

/// Elements that are taken over. Of others only the content is, but see [`GONE`].
#[rustfmt::skip]
pub(super) const KNOWN: &[&str] = &[
    "a", "abbr", "acronym", "address", "article", "aside", "b", "bdi", "bdo", "big", "blockquote",
    "br", "caption", "center", "cite", "code", "col", "colgroup", "data", "dd", "del", "details",
    "dfn", "dir", "div", "dl", "dt", "em", "figcaption", "figure", "font", "footer", "h1", "h2",
    "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "i", "img", "ins", "kbd", "li", "main",
    "mark", "menu", "nav", "ol", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp", "section",
    "small", "span", "strike", "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot",
    "th", "thead", "time", "tr", "tt", "u", "ul", "var", "wbr",
];

/// Elements that are left out with all that is in them.
#[rustfmt::skip]
pub(super) const GONE: &[&str] = &[
    "applet", "audio", "canvas", "embed", "frame", "frameset", "iframe", "math", "noembed",
    "noframes", "noscript", "object", "plaintext", "script", "select", "style", "svg", "template",
    "textarea", "title", "video", "xmp",
];

/// Elements of formulas that are taken over. There are no others that show anything, and some can
/// have HTML in them.
#[rustfmt::skip]
const KNOWN_IN_FORMULAS: &[&str] = &[
    "math", "menclose", "merror", "mfenced", "mfrac", "mi", "mmultiscripts", "mn", "mo", "mover",
    "mpadded", "mphantom", "mprescripts", "mroot", "mrow", "ms", "mspace", "msqrt", "mstyle",
    "msub", "msubsup", "msup", "mtable", "mtd", "mtext", "mtr", "munder", "munderover", "none",
    "semantics",
];

pub(super) const EMPTY: &[&str] = &["br", "col", "hr", "img", "wbr"];

/// Attributes that are taken over, besides all that begin with `data-` or `aria-`.
#[rustfmt::skip]
const KNOWN_ATTRIBUTES: &[&str] = &[
    "abbr", "align", "alt", "bgcolor", "border", "cellpadding", "cellspacing", "char", "charoff",
    "class", "clear", "color", "cols", "colspan", "compact", "datetime", "dir", "display", "face",
    "frame", "headers", "height", "hreflang", "hspace", "id", "lang", "mathbackground",
    "mathcolor", "mathsize", "mathvariant", "noshade", "nowrap", "open", "rel", "reversed", "role",
    "rows", "rowspan", "rules", "scope", "size", "span", "start", "stretchy", "style", "summary",
    "title", "type", "valign", "value", "vspace", "width", "xmlns",
];

/// Attributes that are taken over from HTML that is pasted. Those that a page looks for to do
/// something, such as `id`, `class` and `data-`, are not among them.
#[rustfmt::skip]
const KNOWN_ATTRIBUTES_TO_PASTE: &[&str] = &[
    "align", "alt", "bgcolor", "border", "cellpadding", "cellspacing", "clear", "color", "colspan",
    "compact", "datetime", "dir", "face", "height", "hspace", "lang", "noshade", "nowrap", "open",
    "reversed", "rowspan", "rules", "scope", "size", "span", "start", "title", "type", "valign",
    "value", "vspace", "width",
];

/// Properties that are taken over from the `style` of HTML that is pasted. None of them can put
/// something over other parts of the page.
#[rustfmt::skip]
const KNOWN_PROPERTIES_TO_PASTE: &[&str] = &[
    "background", "background-color", "border", "border-bottom", "border-collapse", "border-color",
    "border-left", "border-radius", "border-right", "border-spacing", "border-style", "border-top",
    "border-width", "color", "direction", "font-family", "font-size", "font-style", "font-variant",
    "font-weight", "height", "letter-spacing", "line-height", "list-style-type", "padding",
    "padding-bottom", "padding-left", "padding-right", "padding-top", "text-align",
    "text-decoration", "text-decoration-color", "text-decoration-line", "text-decoration-style",
    "text-indent", "text-transform", "vertical-align", "white-space", "white-space-collapse",
    "width", "word-spacing",
];

/// What Chromium writes to each paragraph, although it changes nothing.
const SAYS_NOTHING: &[(&str, &str)] = &[
    ("letter-spacing", "normal"),
    ("text-align", "start"),
    ("text-decoration-color", "initial"),
    ("text-decoration-style", "initial"),
    ("text-indent", "0px"),
    ("text-transform", "none"),
    ("white-space", "normal"),
    ("word-spacing", "0px"),
];

/// Elements that begin a line of their own.
#[rustfmt::skip]
pub(crate) const BLOCKS: &[&str] = &[
    "address", "article", "aside", "blockquote", "caption", "center", "col", "colgroup", "dd",
    "details", "dir", "div", "dl", "dt", "figcaption", "figure", "footer", "h1", "h2", "h3", "h4",
    "h5", "h6", "header", "hgroup", "hr", "li", "main", "menu", "nav", "ol", "p", "pre", "section",
    "summary", "table", "tbody", "td", "tfoot", "th", "thead", "tr", "ul",
];

/// Pictures that are not larger than this are not for people, but tell who reads a text.
const SMALLEST_PICTURE: f32 = 3.;

enum Part {
    /// The element with its attributes, and all that is left of its content.
    Whole,
    /// Only the content.
    Content,
    Nothing,
}

/// Returns `html` without what could do something, and with whole addresses.
pub(crate) fn clean_html(cx: &mut JSContext, window: &Window, html: String) -> String {
    let base = window.Document().base_url();
    clean(cx, window, html, &For::Writing(base))
}

/// Returns what may go into a page of `html` from the clipboard.
pub(crate) fn clean_html_to_paste(cx: &mut JSContext, window: &Window, html: String) -> String {
    clean(cx, window, html, &For::Pasting)
}

pub(super) enum For {
    /// The page that writes it has this address.
    Writing(ServoUrl),
    Pasting,
}

fn clean(cx: &mut JSContext, window: &Window, html: String, purpose: &For) -> String {
    let document = parse(cx, window, html);
    let mut clean = String::new();
    let root = document.upcast::<Node>();
    let mut node = root.GetFirstChild();
    while let Some(now) = node {
        let child = begin(&now, purpose, &mut clean).then(|| now.GetFirstChild());
        if let Some(Some(child)) = child {
            node = Some(child);
            continue;
        }
        // On to what comes after this one, or after one around it.
        let mut done = now;
        node = loop {
            end(&done, purpose, &mut clean);
            if let Some(next) = done.GetNextSibling() {
                break Some(next);
            }
            match done.GetParentNode() {
                Some(parent) if &*parent != root => done = parent,
                _ => break None,
            }
        };
    }
    clean
}

/// Nothing runs or loads in this document.
fn parse(cx: &mut JSContext, window: &Window, html: String) -> DomRoot<Document> {
    let around = window.Document();
    let url = window.get_url();
    let document = Document::new(
        cx,
        window,
        HasBrowsingContext::No,
        Some(url.clone()),
        None,
        around.origin().clone(),
        IsHTMLDocument::HTMLDocument,
        Some("text/html".parse().unwrap()),
        None,
        script_traits::DocumentActivity::Inactive,
        DocumentLoader::new(&around.loader()),
        None,
        None,
        false,
        false,
        Some(around.insecure_requests_policy()),
        around.has_trustworthy_ancestor_or_current_origin(),
        around.custom_element_reaction_stack(),
        around.creation_sandboxing_flag_set(),
        around.pipeline_id(),
        around.image_cache(),
    );
    let html = Some(DOMString::from(html));
    ServoParser::parse_html_document(cx, &document, html, url, None, None);
    document
}

fn part(element: &Element, purpose: &For) -> Part {
    let name = &**element.local_name();
    let is_html = |namespace: &Namespace| *namespace == ns!(html);
    if is_html(element.namespace()) {
        // HTML inside of formulas is what makes programs disagree about where a formula ends.
        let parent = element.upcast::<Node>().GetParentNode();
        let is_in_formula = parent
            .and_then(|parent| {
                parent
                    .downcast::<Element>()
                    .map(|it| !is_html(it.namespace()))
            })
            .unwrap_or_default();
        let is_pasted = matches!(purpose, For::Pasting);
        if is_in_formula || GONE.contains(&name) || is_pasted && is_hidden(element) {
            Part::Nothing
        } else if is_pasted && says_nothing(element) {
            Part::Content
        } else if KNOWN.contains(&name) {
            Part::Whole
        } else {
            Part::Content
        }
    } else if matches!(purpose, For::Writing(_)) &&
        *element.namespace() == ns!(mathml) &&
        KNOWN_IN_FORMULAS.contains(&name)
    {
        Part::Whole
    } else {
        Part::Nothing
    }
}

/// Writes the beginning of a node. Returns whether its children come next.
fn begin(node: &Node, purpose: &For, clean: &mut String) -> bool {
    if node.is::<Text>() {
        if let Some(text) = node.downcast::<CharacterData>() {
            match purpose {
                For::Writing(_) => escape(&text.data(), false, clean),
                For::Pasting => escape(&text_to_paste(node, &text.data()), false, clean),
            }
        }
        return false;
    }
    // Comments and the like have nothing for anyone.
    let Some(element) = node.downcast::<Element>() else {
        return false;
    };
    match part(element, purpose) {
        Part::Nothing => return false,
        Part::Content => return true,
        Part::Whole => {},
    }
    let name = element.local_name();
    clean.push('<');
    clean.push_str(name);
    for attribute in element.attrs().borrow().iter() {
        if *attribute.namespace() != ns!() && &**attribute.local_name() != "xmlns" {
            continue;
        }
        let value = attribute.value();
        let address;
        let value = match &**attribute.local_name() {
            "href" if *name == local_name!("a") => {
                address = whole_address(&value, purpose, &["http", "https", "mailto", "tel", "sms"]);
                address.as_deref()
            },
            "src" if *name == local_name!("img") => {
                address = whole_address(&value, purpose, &["http", "https", "data"])
                    .filter(|address| !address.starts_with("data:") || is_picture(address));
                address.as_deref()
            },
            "cite" => {
                address = whole_address(&value, purpose, &["http", "https"]);
                address.as_deref()
            },
            "style" if matches!(purpose, For::Pasting) => {
                address = Some(style_to_paste(&value)).filter(|style| !style.is_empty());
                address.as_deref()
            },
            other if matches!(purpose, For::Pasting) => {
                (KNOWN_ATTRIBUTES_TO_PASTE.contains(&other)).then_some(&**value)
            },
            other => {
                let is_known = KNOWN_ATTRIBUTES.contains(&other) ||
                    (other.starts_with("data-") || other.starts_with("aria-")) &&
                        other.chars().all(is_plain);
                is_known.then_some(&**value)
            },
        };
        if let Some(value) = value {
            clean.push(' ');
            clean.push_str(attribute.local_name());
            clean.push_str("=\"");
            escape(value, true, clean);
            clean.push('"');
        }
    }
    clean.push('>');
    // A parser leaves out the first empty line here.
    if *name == local_name!("pre") {
        clean.push('\n');
    }
    true
}

fn end(node: &Node, purpose: &For, clean: &mut String) {
    let Some(element) = node.downcast::<Element>() else {
        return;
    };
    let name = &**element.local_name();
    if matches!(part(element, purpose), Part::Whole) && !EMPTY.contains(&name) {
        clean.push_str("</");
        clean.push_str(name);
        clean.push('>');
    }
}

/// Whether a character in the name of an attribute means nothing else in HTML.
fn is_plain(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':')
}

fn is_picture(address: &str) -> bool {
    ["png", "jpeg", "gif", "webp"]
        .iter()
        .any(|kind| address.starts_with(&format!("data:image/{kind}")))
}

/// The address as it is anywhere else, if it begins with one of `schemes`.
///
/// What is pasted does not say where it is from, and must not become an address of the page that it
/// goes into.
pub(super) fn whole_address(address: &str, purpose: &For, schemes: &[&str]) -> Option<String> {
    let base = match purpose {
        For::Writing(base) => Some(base),
        For::Pasting => None,
    };
    let url = ServoUrl::parse_with_base(base, address).ok()?;
    schemes.contains(&url.scheme()).then(|| url.into_string())
}

pub(super) fn escape(text: &str, is_attribute: bool, clean: &mut String) {
    for character in text.chars() {
        match character {
            '&' => clean.push_str("&amp;"),
            '<' => clean.push_str("&lt;"),
            '>' => clean.push_str("&gt;"),
            '\u{a0}' => clean.push_str("&nbsp;"),
            '"' if is_attribute => clean.push_str("&quot;"),
            _ => clean.push(character),
        }
    }
}

fn attribute(element: &Element, name: &str) -> Option<String> {
    (element.attrs().borrow().iter())
        .find(|attribute| *attribute.namespace() == ns!() && &**attribute.local_name() == name)
        .map(|attribute| (**attribute.value()).to_owned())
}

/// The properties in a `style`, with names in small letters.
fn properties(style: &str) -> impl Iterator<Item = (String, &str)> {
    style.split(';').filter_map(|part| {
        let (name, value) = part.split_once(':')?;
        Some((name.trim().to_ascii_lowercase(), value.trim()))
    })
}

fn has_property(element: &Element, is_it: impl Fn(&str, &str) -> bool) -> bool {
    attribute(element, "style").is_some_and(|style| {
        properties(&style).any(|(name, value)| is_it(&name, &value.to_ascii_lowercase()))
    })
}

/// Whether the user did not see this where they copied it. This goes for lines that are only for the
/// list of mails, and for pictures that only tell somebody that they were loaded.
fn is_hidden(element: &Element) -> bool {
    let is_hidden = attribute(element, "hidden").is_some() ||
        has_property(element, |name, value| match name {
            "display" => value.starts_with("none"),
            "visibility" => value.starts_with("hidden") || value.starts_with("collapse"),
            "mso-hide" => value.starts_with("all"),
            "opacity" => value.parse() == Ok(0_f32),
            _ => false,
        });
    let is_tiny = |value: &str| {
        let number = value.trim().trim_end_matches("px").trim_end();
        number.parse().is_ok_and(|size: f32| size <= SMALLEST_PICTURE)
    };
    is_hidden ||
        *element.local_name() == local_name!("img") &&
            (["width", "height"]
                .iter()
                .any(|name| attribute(element, name).is_some_and(|value| is_tiny(&value))) ||
                has_property(element, |name, value| {
                    matches!(name, "width" | "height" | "max-width" | "max-height") &&
                        is_tiny(value)
                }))
}

/// Whether an element changes nothing. Google Docs puts all into a `<b>` that is not bold.
fn says_nothing(element: &Element) -> bool {
    match &**element.local_name() {
        "b" | "strong" => has_property(element, |name, value| {
            name == "font-weight" && matches!(value, "normal" | "400")
        }),
        "span" | "font" => !element.attrs().borrow().iter().any(|attribute| {
            match &**attribute.local_name() {
                "style" => !style_to_paste(&attribute.value()).is_empty(),
                other => KNOWN_ATTRIBUTES_TO_PASTE.contains(&other),
            }
        }),
        _ => false,
    }
}

/// Only properties that are known, with values that cannot have an address in them.
fn style_to_paste(style: &str) -> String {
    let mut clean = String::new();
    for (name, value) in properties(style) {
        let value = value
            .strip_suffix("!important")
            .unwrap_or(value)
            .trim_end();
        if value.is_empty() ||
            !KNOWN_PROPERTIES_TO_PASTE.contains(&&*name) ||
            !is_harmless_value(value) ||
            SAYS_NOTHING.contains(&(&*name, value))
        {
            continue;
        }
        if !clean.is_empty() {
            clean.push(' ');
        }
        clean.push_str(&name);
        clean.push_str(": ");
        clean.push_str(value);
        clean.push(';');
    }
    clean
}

fn is_harmless_value(value: &str) -> bool {
    const FUNCTIONS: &[&str] = &["rgb", "rgba", "hsl", "hsla"];
    let is_harmless = |character: char| {
        character.is_alphanumeric() || " -_.,%#+'\"()".contains(character)
    };
    // These could move a text over other parts of the page.
    let is_negative = value.match_indices('-').any(|(place, _)| {
        value[place + 1..].starts_with(|next: char| next.is_ascii_digit() || next == '.')
    });
    let has_pairs = |quote| value.matches(quote).count() % 2 == 0;
    !is_negative &&
        value.chars().all(is_harmless) &&
        has_pairs('"') &&
        has_pairs('\'') &&
        value.matches('(').count() == value.matches(')').count() &&
        value.match_indices('(').all(|(place, _)| {
            let before = &value[..place];
            let name = before
                .rsplit(|character: char| !character.is_ascii_alphanumeric())
                .next()
                .unwrap_or_default();
            FUNCTIONS.contains(&&*name.to_ascii_lowercase())
        })
}

/// Line breaks of the source are spaces, or nothing between paragraphs. Editors often show them as
/// they are.
fn text_to_paste<'a>(node: &Node, text: &'a str) -> Cow<'a, str> {
    let is_space = |character: char| matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{c}');
    if !text.contains(|character: char| is_space(character) && character != ' ') &&
        !text.contains("  ")
    {
        return Cow::Borrowed(text);
    }
    let mut ancestor = node.GetParentNode();
    while let Some(now) = ancestor {
        if let Some(element) = now.downcast::<Element>() &&
            (*element.local_name() == local_name!("pre") ||
                has_property(element, |name, value| {
                    name.starts_with("white-space") &&
                        (value.starts_with("pre") || value.starts_with("break-spaces"))
                }))
        {
            return Cow::Borrowed(text);
        }
        ancestor = now.GetParentNode();
    }
    if text.chars().all(is_space) && text.contains('\n') && is_between_blocks(node) {
        return Cow::Borrowed("");
    }
    let mut shorter = String::with_capacity(text.len());
    for character in text.chars() {
        if !is_space(character) {
            shorter.push(character);
        } else if !shorter.ends_with(' ') {
            shorter.push(' ');
        }
    }
    Cow::Owned(shorter)
}

/// Whether a text begins or ends a block, or is beside one.
fn is_between_blocks(text: &Node) -> bool {
    let is_block = |node: &Node| match node.downcast::<Element>() {
        Some(element) => BLOCKS.contains(&&**element.local_name()),
        None => false,
    };
    let is_in_block = text.GetParentNode().is_some_and(|parent| {
        is_block(&parent) ||
            parent.downcast::<Element>().is_some_and(|parent| {
                matches!(*parent.local_name(), local_name!("body") | local_name!("html"))
            })
    });
    // Comments stand around what was copied.
    let is_seen = |node: &DomRoot<Node>| node.is::<Element>() || node.is::<Text>();
    let mut before = text.GetPreviousSibling();
    while let Some(node) = before.take_if(|node| !is_seen(node)) {
        before = node.GetPreviousSibling();
    }
    let mut after = text.GetNextSibling();
    while let Some(node) = after.take_if(|node| !is_seen(node)) {
        after = node.GetNextSibling();
    }
    [before, after].iter().any(|beside| match beside {
        Some(node) => is_block(node),
        None => is_in_block,
    })
}
