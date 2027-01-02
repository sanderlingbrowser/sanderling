/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: reads the plain HTML that scripts usually assign to `innerHTML`.
//!
//! The full parser needs a document of its own for every fragment, which costs far more than
//! the fragment itself when a script sets `innerHTML` thousands of times. This reader handles
//! markup for which the full parser does nothing surprising: known elements, properly nested
//! and closed. For anything else it gives up before a single node has been created, and the
//! full parser does the work. It must never accept markup that the full parser would turn
//! into a different tree, so when in doubt it gives up.

use std::borrow::Cow;
use std::ops::Range;

use html5ever::{LocalName, local_name};
use style::attr::AttrValue;
use stylo_atoms::Atom;

use crate::dom::element::element::subtree_filter_bits;

/// Deeper markup than this is left to the full parser.
const MAX_DEPTH: usize = 128;

#[derive(Debug, PartialEq)]
pub(crate) enum Step<'a> {
    /// Create an element in the current one and move into it.
    Open {
        name: LocalName,
        /// Where its attributes are in [`SimpleHtml::attributes`].
        attributes: Range<usize>,
    },
    /// Move back out of the current element.
    Close,
    /// Create a text node in the current element.
    Text(Cow<'a, str>),
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct SimpleHtml<'a> {
    pub(crate) steps: Vec<Step<'a>>,
    pub(crate) attributes: Vec<(&'a str, Cow<'a, str>)>,
}

/// What the "in body" insertion mode does with an element.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// No effect on the elements around it.
    Phrasing,
    /// Closes an open `p`, and is "special" when looking for an `li` to close.
    Block,
    /// Like `Block`, but the search for an open `li` continues past it.
    TransparentBlock,
    Paragraph,
    Heading,
    ListItem,
    /// Special, but does not close a `p`. May not be nested.
    Button,
    /// Closes an open link.
    Link,
    /// Has no content and no end tag.
    Void,
    /// `Void`, and closes an open `p`.
    VoidBlock,
}

/// Sanderling: returns both the insertion-mode [`Kind`] and the pre-interned static [`LocalName`]
/// so callers avoid per-tag `LocalName::from` string-cache lookups.
fn kind_of(name: &str) -> Option<(Kind, LocalName)> {
    Some(match name {
        "abbr" => (Kind::Phrasing, local_name!("abbr")),
        "b" => (Kind::Phrasing, local_name!("b")),
        "bdi" => (Kind::Phrasing, local_name!("bdi")),
        "bdo" => (Kind::Phrasing, local_name!("bdo")),
        "cite" => (Kind::Phrasing, local_name!("cite")),
        "code" => (Kind::Phrasing, local_name!("code")),
        "data" => (Kind::Phrasing, local_name!("data")),
        "del" => (Kind::Phrasing, local_name!("del")),
        "dfn" => (Kind::Phrasing, local_name!("dfn")),
        "em" => (Kind::Phrasing, local_name!("em")),
        "i" => (Kind::Phrasing, local_name!("i")),
        "ins" => (Kind::Phrasing, local_name!("ins")),
        "kbd" => (Kind::Phrasing, local_name!("kbd")),
        "label" => (Kind::Phrasing, local_name!("label")),
        "mark" => (Kind::Phrasing, local_name!("mark")),
        "q" => (Kind::Phrasing, local_name!("q")),
        "s" => (Kind::Phrasing, local_name!("s")),
        "samp" => (Kind::Phrasing, local_name!("samp")),
        "small" => (Kind::Phrasing, local_name!("small")),
        "span" => (Kind::Phrasing, local_name!("span")),
        "strong" => (Kind::Phrasing, local_name!("strong")),
        "sub" => (Kind::Phrasing, local_name!("sub")),
        "sup" => (Kind::Phrasing, local_name!("sup")),
        "time" => (Kind::Phrasing, local_name!("time")),
        "u" => (Kind::Phrasing, local_name!("u")),
        "var" => (Kind::Phrasing, local_name!("var")),
        "article" => (Kind::Block, local_name!("article")),
        "aside" => (Kind::Block, local_name!("aside")),
        "blockquote" => (Kind::Block, local_name!("blockquote")),
        "figcaption" => (Kind::Block, local_name!("figcaption")),
        "figure" => (Kind::Block, local_name!("figure")),
        "footer" => (Kind::Block, local_name!("footer")),
        "header" => (Kind::Block, local_name!("header")),
        "main" => (Kind::Block, local_name!("main")),
        "nav" => (Kind::Block, local_name!("nav")),
        "ol" => (Kind::Block, local_name!("ol")),
        "section" => (Kind::Block, local_name!("section")),
        "ul" => (Kind::Block, local_name!("ul")),
        "address" => (Kind::TransparentBlock, local_name!("address")),
        "div" => (Kind::TransparentBlock, local_name!("div")),
        "p" => (Kind::Paragraph, local_name!("p")),
        "h1" => (Kind::Heading, local_name!("h1")),
        "h2" => (Kind::Heading, local_name!("h2")),
        "h3" => (Kind::Heading, local_name!("h3")),
        "h4" => (Kind::Heading, local_name!("h4")),
        "h5" => (Kind::Heading, local_name!("h5")),
        "h6" => (Kind::Heading, local_name!("h6")),
        "li" => (Kind::ListItem, local_name!("li")),
        "button" => (Kind::Button, local_name!("button")),
        "a" => (Kind::Link, local_name!("a")),
        "br" => (Kind::Void, local_name!("br")),
        "img" => (Kind::Void, local_name!("img")),
        "input" => (Kind::Void, local_name!("input")),
        "wbr" => (Kind::Void, local_name!("wbr")),
        "hr" => (Kind::VoidBlock, local_name!("hr")),
        _ => return None,
    })
}

/// Whether the full parser reads the content of this HTML element as ordinary markup. It does
/// not for elements such as `textarea`, `style` and `table`.
pub(crate) fn is_simple_context(name: &str) -> bool {
    match kind_of(name) {
        Some((kind, _)) => !matches!(kind, Kind::Void | Kind::VoidBlock),
        None => matches!(
            name,
            "body" | "dd" | "details" | "dl" | "dt" | "fieldset" | "form" | "legend" | "pre" |
                "summary" | "td" | "th"
        ),
    }
}

/// The names of attributes, without asking the table of all names for each one again: a list
/// repeats the same few names in each of its items.
#[derive(Default)]
pub(crate) struct AttributeNames<'a> {
    others: Vec<(&'a str, LocalName)>,
}

impl<'a> AttributeNames<'a> {
    const MOST: usize = 8;

    pub(crate) fn get(&mut self, name: &'a str) -> LocalName {
        match name {
            "class" => return local_name!("class"),
            "id" => return local_name!("id"),
            "type" => return local_name!("type"),
            "value" => return local_name!("value"),
            "href" => return local_name!("href"),
            "src" => return local_name!("src"),
            "style" => return local_name!("style"),
            "title" => return local_name!("title"),
            "for" => return local_name!("for"),
            _ => {},
        }
        if let Some((_, known)) = self.others.iter().find(|(other, _)| *other == name) {
            return known.clone();
        }
        let new = LocalName::from(name);
        if self.others.len() < Self::MOST {
            self.others.push((name, new.clone()));
        }
        new
    }
}

/// The values of `class` attributes, without taking each one apart again.
#[derive(Default)]
pub(crate) struct KnownClasses<'a> {
    known: Vec<KnownClass<'a>>,
}

struct KnownClass<'a> {
    value: &'a str,
    parsed: AttrValue,
    /// See [`subtree_filter_bits`].
    bits: u64,
}

impl<'a> KnownClasses<'a> {
    const MOST: usize = 16;

    pub(crate) fn parse(&mut self, value: Cow<'a, str>) -> (AttrValue, u64) {
        if let Some(known) = self.known.iter().find(|known| known.value == value) {
            return (known.parsed.clone(), known.bits);
        }
        let mut classes: Vec<Atom> = Vec::new();
        let mut bits = 0;
        // Whether the value is what its classes give when they are put together again.
        let mut is_in_order = true;
        if !value.is_empty() {
            for class in value.split(|c: char| c.is_ascii() && (is_space(c as u8) || c == '\r')) {
                let class = Atom::from(class);
                if class.is_empty() || classes.contains(&class) {
                    is_in_order = false;
                    continue;
                }
                bits |= subtree_filter_bits(&class);
                classes.push(class);
            }
            is_in_order &= !value.contains(['\t', '\n', '\x0c', '\r']);
        }
        let parsed = if is_in_order {
            // Its text is only made if somebody asks for it.
            AttrValue::from(classes)
        } else {
            AttrValue::TokenList(String::from(&*value).into(), classes)
        };
        if let Cow::Borrowed(value) = value &&
            self.known.len() < Self::MOST
        {
            self.known.push(KnownClass {
                value,
                parsed: parsed.clone(),
                bits,
            });
        }
        (parsed, bits)
    }
}

/// Reads `html`, or returns `None` if it needs the full parser. Only for the content of an
/// element for which [`is_simple_context`] is true.
pub(crate) fn read(html: &str) -> Option<SimpleHtml<'_>> {
    // Sanderling: pre-size output buffers from input length to avoid repeated Vec reallocations.
    let mut reader = Reader {
        rest: html,
        open: Vec::new(),
        known: Default::default(),
        output: SimpleHtml {
            steps: Vec::with_capacity((html.len() / 12).clamp(2, 4096)),
            attributes: Vec::with_capacity((html.len() / 32).min(1024)),
        },
    };
    while !reader.rest.is_empty() {
        if let Some(rest) = reader.rest.strip_prefix("</") {
            reader.rest = rest;
            reader.end_tag()?;
        } else if let Some(rest) = reader.rest.strip_prefix('<') {
            reader.rest = rest;
            reader.start_tag()?;
        } else {
            let (length, is_plain) = length_until(reader.rest.as_bytes(), b'<');
            let text = decode(reader.take(length), is_plain)?;
            push(&mut reader.output.steps, || Step::Text(text));
        }
    }
    reader.open.is_empty().then_some(reader.output)
}

struct Reader<'a> {
    rest: &'a str,
    open: Vec<(&'a str, Kind)>,
    /// What [`kind_of`] has said about the names of elements lately: a list repeats the same few.
    known: [Option<(&'a str, Kind, LocalName)>; 8],
    output: SimpleHtml<'a>,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    /// Takes the longest start of the input whose bytes are all of this kind, see [`KINDS`].
    fn take_all(&mut self, kind: u8) -> &'a str {
        let length = self
            .rest
            .bytes()
            .position(|byte| KINDS[usize::from(byte)] & kind == 0)
            .unwrap_or(self.rest.len());
        self.take(length)
    }

    fn skip(&mut self, expected: char) -> Option<()> {
        self.rest = self.rest.strip_prefix(expected)?;
        Some(())
    }

    fn tag_name(&mut self) -> &'a str {
        self.take_all(IN_TAG_NAMES)
    }

    fn kind_of(&mut self, name: &'a str) -> Option<(Kind, LocalName)> {
        let place = (name.len() ^ usize::from(*name.as_bytes().first()?)) % self.known.len();
        if let Some((known, kind, local_name)) = &self.known[place] &&
            *known == name
        {
            return Some((*kind, local_name.clone()));
        }
        let (kind, local_name) = kind_of(name)?;
        self.known[place] = Some((name, kind, local_name.clone()));
        Some((kind, local_name))
    }

    fn end_tag(&mut self) -> Option<()> {
        let name = self.tag_name();
        self.skip('>')?;
        let (open, _) = self.open.pop()?;
        if open != name {
            return None;
        }
        self.output.steps.push(Step::Close);
        Some(())
    }

    fn start_tag(&mut self) -> Option<()> {
        let raw_name = self.tag_name();
        let (kind, name) = self.kind_of(raw_name)?;
        if !self.fits_here(kind) || self.open.len() == MAX_DEPTH {
            return None;
        }

        let first = self.output.attributes.len();
        let is_void = matches!(kind, Kind::Void | Kind::VoidBlock);
        loop {
            let space = self.take_all(SPACES);
            if self.skip('>').is_some() {
                break;
            }
            if is_void && self.rest.starts_with("/>") {
                self.take(2);
                break;
            }
            if space.is_empty() {
                return None;
            }
            self.attribute(first)?;
        }

        let attributes = first..self.output.attributes.len();
        push(&mut self.output.steps, || Step::Open { name, attributes });
        if is_void {
            self.output.steps.push(Step::Close);
        } else {
            self.open.push((raw_name, kind));
        }
        Some(())
    }

    /// Whether the full parser would put this element in the current one without closing
    /// anything first.
    fn fits_here(&self, kind: Kind) -> bool {
        let is_open = |wanted| self.open.iter().any(|(_, kind)| *kind == wanted);
        match kind {
            Kind::Phrasing | Kind::Void => true,
            Kind::Block | Kind::TransparentBlock | Kind::Paragraph | Kind::VoidBlock => {
                !is_open(Kind::Paragraph)
            },
            Kind::Heading => {
                !is_open(Kind::Paragraph) &&
                    !matches!(self.open.last(), Some((_, Kind::Heading)))
            },
            Kind::ListItem => {
                !is_open(Kind::Paragraph) &&
                    !self
                        .open
                        .iter()
                        .rev()
                        .take_while(|(_, kind)| {
                            matches!(
                                kind,
                                Kind::Phrasing |
                                    Kind::Link |
                                    Kind::TransparentBlock |
                                    Kind::Paragraph |
                                    Kind::ListItem
                            )
                        })
                        .any(|(_, kind)| *kind == Kind::ListItem)
            },
            Kind::Button => !is_open(Kind::Button),
            Kind::Link => !is_open(Kind::Link),
        }
    }

    /// Reads one attribute of the element whose attributes start at `first`.
    fn attribute(&mut self, first: usize) -> Option<()> {
        let name = self.take_all(IN_ATTRIBUTE_NAMES);
        // Event handlers, custom elements and nonces have rules of their own.
        if name.is_empty() || name.starts_with("on") || matches!(name, "is" | "nonce" | "customelementregistry") {
            return None;
        }
        if self.output.attributes[first..].iter().any(|(other, _)| *other == name) {
            return None;
        }

        let mut value = Cow::Borrowed("");
        if self.skip('=').is_some() {
            let quote = *self.rest.as_bytes().first()?;
            if matches!(quote, b'"' | b'\'') {
                self.take(1);
                let (length, is_plain) = length_until(self.rest.as_bytes(), quote);
                value = decode(self.take(length), is_plain)?;
                // There is none if the markup ends before.
                self.skip(char::from(quote))?;
            } else {
                let text = self.take_all(IN_BARE_VALUES);
                // The value goes on until a space or `>`, whatever is in between.
                if text.is_empty() || !self.rest.starts_with([' ', '\t', '\n', '\x0c', '>']) {
                    return None;
                }
                value = Cow::Borrowed(text);
            }
        } else if !self.rest.starts_with([' ', '\t', '\n', '>', '/']) {
            return None;
        } else if self.rest.trim_start_matches([' ', '\t', '\n', '\x0c']).starts_with('=') {
            // `name = value` is allowed, but rare.
            return None;
        }
        push(&mut self.output.attributes, || (name, value));
        Some(())
    }
}

/// As [`Vec::push`], but makes the item where it will be. `push` makes it elsewhere and copies it
/// at once, for which the processor has to wait, see `RootCollection::unroot`.
fn push<T>(items: &mut Vec<T>, make: impl FnOnce() -> T) {
    items.extend(std::iter::once_with(make));
}

const SPACES: u8 = 1;
const IN_TAG_NAMES: u8 = 2;
const IN_ATTRIBUTE_NAMES: u8 = 4;
const IN_BARE_VALUES: u8 = 8;

/// Where each byte may be, among these four. Only ASCII is anywhere.
static KINDS: [u8; 256] = {
    let mut kinds = [0; 256];
    let mut byte = 0;
    while byte < 0x80 {
        let it = byte as u8;
        if is_space(it) {
            kinds[byte] |= SPACES;
        }
        if it.is_ascii_lowercase() || it.is_ascii_digit() {
            kinds[byte] |= IN_TAG_NAMES | IN_ATTRIBUTE_NAMES;
        }
        if matches!(it, b'-' | b'_') {
            kinds[byte] |= IN_ATTRIBUTE_NAMES;
        }
        if it.is_ascii_alphanumeric() || matches!(it, b'-' | b'_' | b'.' | b'#' | b'%') {
            kinds[byte] |= IN_BARE_VALUES;
        }
        byte += 1;
    }
    kinds
};

const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c')
}

/// How many bytes there are before the first `end`, or at all, and whether none of them is `&`,
/// `\0` or `\r`. Looks at eight at a time: scripts often have long lines of spaces between their
/// tags. `end` must be ASCII and none of these three.
fn length_until(text: &[u8], end: u8) -> (usize, bool) {
    const ONES: u64 = u64::MAX / 0xff;
    const HIGHEST: u64 = ONES << 7;
    /// The highest bit of each byte that is zero. Above the lowest of these, others may be marked too.
    fn zeros(word: u64) -> u64 {
        word.wrapping_sub(ONES) & !word & HIGHEST
    }
    fn special(word: u64) -> u64 {
        zeros(word) | zeros(word ^ (ONES * b'&' as u64)) | zeros(word ^ (ONES * b'\r' as u64))
    }

    let ends = ONES * u64::from(end);
    let mut found = 0;
    let (words, rest) = text.as_chunks::<8>();
    for (index, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let end = zeros(word ^ ends);
        if end != 0 {
            let bits_before = end.trailing_zeros() & !7;
            found |= special(word) & ((1 << bits_before) - 1);
            return (8 * index + bits_before as usize / 8, found == 0);
        }
        found |= special(word);
    }
    let before = rest.iter().position(|byte| *byte == end).unwrap_or(rest.len());
    let is_plain = found == 0 &&
        !rest[..before].iter().any(|byte| matches!(byte, b'&' | b'\0' | b'\r'));
    (text.len() - rest.len() + before, is_plain)
}

/// Replaces the most common character references. Gives up on others, and on characters that
/// the full parser changes. `is_plain` says that there are none of either.
fn decode(text: &str, is_plain: bool) -> Option<Cow<'_, str>> {
    if is_plain {
        return Some(Cow::Borrowed(text));
    }
    if text.contains(['\0', '\r']) {
        return None;
    }
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        let (before, reference) = rest.split_at(start);
        decoded.push_str(before);
        let end = reference.find(';')?;
        decoded.push(match &reference[1..end] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" | "#39" | "#039" | "#x27" => '\'',
            "nbsp" => '\u{a0}',
            _ => return None,
        });
        rest = &reference[end + 1..];
    }
    decoded.push_str(rest);
    Some(Cow::Owned(decoded))
}
