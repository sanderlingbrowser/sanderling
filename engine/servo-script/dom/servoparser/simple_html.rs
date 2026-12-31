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
use smallvec::SmallVec;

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
    /// Sanderling: create a comment node in the current element.
    Comment(Cow<'a, str>),
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct SimpleHtml<'a> {
    // Sanderling: store steps and attributes inline for small/medium fragments (such as
    // TipTap's `elementFromString` and TodoMVC rows) to avoid per-parse heap allocations.
    pub(crate) steps: SmallVec<[Step<'a>; 16]>,
    pub(crate) attributes: SmallVec<[(&'a str, Cow<'a, str>); 8]>,
    /// Sanderling: whether the markup contains a `<form>` element (requires checking that the
    /// fragment context has no inclusive `<form>` ancestor per HTML5 Step 11).
    pub(crate) has_form: bool,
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
    /// `dt` / `dd`: closes an open `dt` or `dd` up to a non-transparent special element, and closes `p`.
    DescItem,
    /// `form`: closes an open `p`, special, and may not be nested inside another `form`.
    Form,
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
        "audio" => (Kind::Phrasing, local_name!("audio")),
        "b" => (Kind::Phrasing, local_name!("b")),
        "bdi" => (Kind::Phrasing, local_name!("bdi")),
        "bdo" => (Kind::Phrasing, local_name!("bdo")),
        "big" => (Kind::Phrasing, local_name!("big")),
        "canvas" => (Kind::Phrasing, local_name!("canvas")),
        "cite" => (Kind::Phrasing, local_name!("cite")),
        "code" => (Kind::Phrasing, local_name!("code")),
        "data" => (Kind::Phrasing, local_name!("data")),
        "del" => (Kind::Phrasing, local_name!("del")),
        "dfn" => (Kind::Phrasing, local_name!("dfn")),
        "em" => (Kind::Phrasing, local_name!("em")),
        "font" => (Kind::Phrasing, local_name!("font")),
        "i" => (Kind::Phrasing, local_name!("i")),
        "ins" => (Kind::Phrasing, local_name!("ins")),
        "kbd" => (Kind::Phrasing, local_name!("kbd")),
        "label" => (Kind::Phrasing, local_name!("label")),
        "legend" => (Kind::Phrasing, local_name!("legend")),
        "mark" => (Kind::Phrasing, local_name!("mark")),
        "meter" => (Kind::Phrasing, local_name!("meter")),
        "output" => (Kind::Phrasing, local_name!("output")),
        "picture" => (Kind::Phrasing, local_name!("picture")),
        "progress" => (Kind::Phrasing, local_name!("progress")),
        "q" => (Kind::Phrasing, local_name!("q")),
        "s" => (Kind::Phrasing, local_name!("s")),
        "samp" => (Kind::Phrasing, local_name!("samp")),
        "small" => (Kind::Phrasing, local_name!("small")),
        "span" => (Kind::Phrasing, local_name!("span")),
        "strike" => (Kind::Phrasing, local_name!("strike")),
        "strong" => (Kind::Phrasing, local_name!("strong")),
        "sub" => (Kind::Phrasing, local_name!("sub")),
        "sup" => (Kind::Phrasing, local_name!("sup")),
        "time" => (Kind::Phrasing, local_name!("time")),
        "tt" => (Kind::Phrasing, local_name!("tt")),
        "u" => (Kind::Phrasing, local_name!("u")),
        "var" => (Kind::Phrasing, local_name!("var")),
        "video" => (Kind::Phrasing, local_name!("video")),
        "article" => (Kind::Block, local_name!("article")),
        "aside" => (Kind::Block, local_name!("aside")),
        "blockquote" => (Kind::Block, local_name!("blockquote")),
        "center" => (Kind::Block, local_name!("center")),
        "details" => (Kind::Block, local_name!("details")),
        "dl" => (Kind::Block, local_name!("dl")),
        "fieldset" => (Kind::Block, local_name!("fieldset")),
        "figcaption" => (Kind::Block, local_name!("figcaption")),
        "figure" => (Kind::Block, local_name!("figure")),
        "footer" => (Kind::Block, local_name!("footer")),
        "header" => (Kind::Block, local_name!("header")),
        "hgroup" => (Kind::Block, local_name!("hgroup")),
        "main" => (Kind::Block, local_name!("main")),
        "menu" => (Kind::Block, local_name!("menu")),
        "nav" => (Kind::Block, local_name!("nav")),
        "ol" => (Kind::Block, local_name!("ol")),
        "pre" => (Kind::Block, local_name!("pre")),
        "search" => (Kind::Block, local_name!("search")),
        "section" => (Kind::Block, local_name!("section")),
        "summary" => (Kind::Block, local_name!("summary")),
        "ul" => (Kind::Block, local_name!("ul")),
        "address" => (Kind::TransparentBlock, local_name!("address")),
        "dialog" => (Kind::TransparentBlock, local_name!("dialog")),
        "div" => (Kind::TransparentBlock, local_name!("div")),
        "p" => (Kind::Paragraph, local_name!("p")),
        "h1" => (Kind::Heading, local_name!("h1")),
        "h2" => (Kind::Heading, local_name!("h2")),
        "h3" => (Kind::Heading, local_name!("h3")),
        "h4" => (Kind::Heading, local_name!("h4")),
        "h5" => (Kind::Heading, local_name!("h5")),
        "h6" => (Kind::Heading, local_name!("h6")),
        "li" => (Kind::ListItem, local_name!("li")),
        "dd" => (Kind::DescItem, local_name!("dd")),
        "dt" => (Kind::DescItem, local_name!("dt")),
        "form" => (Kind::Form, local_name!("form")),
        "button" => (Kind::Button, local_name!("button")),
        "a" => (Kind::Link, local_name!("a")),
        "area" => (Kind::Void, local_name!("area")),
        "br" => (Kind::Void, local_name!("br")),
        "img" => (Kind::Void, local_name!("img")),
        "input" => (Kind::Void, local_name!("input")),
        "source" => (Kind::Void, local_name!("source")),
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
        None => matches!(name, "body" | "td" | "th"),
    }
}

/// Reads `html`, or returns `None` if it needs the full parser. Only for the content of an
/// element for which [`is_simple_context`] is true.
pub(crate) fn read(html: &str) -> Option<SimpleHtml<'_>> {
    // Sanderling: keep `open` stack and small outputs inline on the stack (zero heap
    // allocations for typical small/medium fragments) and dispatch `<` in a single byte check.
    let mut output = SimpleHtml::default();
    let balanced = {
        let mut reader = Reader {
            rest: html,
            open: SmallVec::new(),
            output: &mut output,
        };
        while !reader.rest.is_empty() {
            if let Some(after_lt) = reader.rest.strip_prefix('<') {
                match after_lt.as_bytes().first() {
                    Some(b'/') => {
                        reader.rest = &after_lt[1..];
                        reader.end_tag()?;
                    },
                    Some(b'!') => {
                        reader.rest = after_lt.strip_prefix("!--")?;
                        reader.comment()?;
                    },
                    _ => {
                        reader.rest = after_lt;
                        reader.start_tag()?;
                    },
                }
            } else {
                let end = reader.rest.find('<').unwrap_or(reader.rest.len());
                let text = decode(reader.take(end))?;
                reader.output.steps.push(Step::Text(text));
            }
        }
        reader.open.is_empty()
    };
    balanced.then_some(output)
}

struct Reader<'a, 'out> {
    rest: &'a str,
    open: SmallVec<[(&'a str, Kind); 16]>,
    output: &'out mut SimpleHtml<'a>,
}

impl<'a> Reader<'a, '_> {
    fn take(&mut self, length: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    /// Takes the longest start of the input whose bytes are all `accepted`, which must
    /// only accept ASCII.
    fn take_while(&mut self, accepted: impl Fn(u8) -> bool) -> &'a str {
        let length = self
            .rest
            .bytes()
            .position(|byte| !accepted(byte))
            .unwrap_or(self.rest.len());
        self.take(length)
    }

    fn skip(&mut self, expected: char) -> Option<()> {
        self.rest = self.rest.strip_prefix(expected)?;
        Some(())
    }

    fn tag_name(&mut self) -> &'a str {
        self.take_while(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    }

    /// Sanderling: reads an HTML comment after the leading `<!--`, rejecting abrupt-closing
    /// comments (`<!-->`, `<!--->`), NUL, `--` (including `--!>` / nested `<!--`), and trailing
    /// `-`/`!` so edge-case comment states fall back to `html5ever`.
    fn comment(&mut self) -> Option<()> {
        if self.rest.starts_with('>') || self.rest.starts_with("->") {
            return None;
        }
        let end = self.rest.find("-->")?;
        let text = &self.rest[..end];
        if text.as_bytes().contains(&b'\0') ||
            text.contains("--") ||
            text.ends_with(['-', '!'])
        {
            return None;
        }
        let normalized = normalize_newlines(text);
        self.rest = &self.rest[end + 3..];
        self.output.steps.push(Step::Comment(normalized));
        Some(())
    }

    fn end_tag(&mut self) -> Option<()> {
        let name = self.tag_name();
        // Sanderling: HTML5 allows ASCII whitespace between an end tag's name and `>`.
        self.take_while(is_space);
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
        let (kind, name) = kind_of(raw_name)?;
        if !self.fits_here(kind) || self.open.len() == MAX_DEPTH {
            return None;
        }
        if kind == Kind::Form {
            self.output.has_form = true;
        }

        let first = self.output.attributes.len();
        let is_void = matches!(kind, Kind::Void | Kind::VoidBlock);
        loop {
            let space = self.take_while(is_space);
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
        self.output.steps.push(Step::Open { name, attributes });
        if is_void {
            self.output.steps.push(Step::Close);
        } else {
            self.open.push((raw_name, kind));
            // Sanderling: HTML5 "in body" strips one leading LF immediately after `<pre>`.
            // Bail on leading `&` in case it is a character reference for LF (`&#10;`/`&NewLine;`).
            if raw_name == "pre" {
                if self.rest.starts_with("\r\n") {
                    self.take(2);
                } else if self.rest.starts_with(['\n', '\r']) {
                    self.take(1);
                } else if self.rest.starts_with('&') {
                    return None;
                }
            }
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
            Kind::Form => !is_open(Kind::Paragraph) && !is_open(Kind::Form),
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
            Kind::DescItem => {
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
                                    Kind::DescItem
                            )
                        })
                        .any(|(_, kind)| *kind == Kind::DescItem)
            },
            Kind::Button => !is_open(Kind::Button),
            Kind::Link => !is_open(Kind::Link),
        }
    }

    /// Reads one attribute of the element whose attributes start at `first`.
    fn attribute(&mut self, first: usize) -> Option<()> {
        let name = self.take_while(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        });
        // Event handlers, custom elements and nonces have rules of their own.
        if name.is_empty() || name.starts_with("on") || matches!(name, "is" | "nonce") {
            return None;
        }
        if self.output.attributes[first..].iter().any(|(other, _)| *other == name) {
            return None;
        }

        let mut value = Cow::Borrowed("");
        if self.skip('=').is_some() {
            let quote = self.rest.chars().next()?;
            if matches!(quote, '"' | '\'') {
                self.take(1);
                let end = self.rest.find(quote)?;
                value = decode(self.take(end))?;
                self.take(1);
            } else {
                let text = self.take_while(|byte| {
                    matches!(byte, b'!'..=b'~') &&
                        !matches!(byte, b'"' | b'\'' | b'=' | b'<' | b'>' | b'`' | b'&')
                });
                // Sanderling: unquoted attribute value runs until ASCII whitespace or `>`.
                // Bail on trailing `/` right before `>` so self-closing vs value ambiguity goes
                // to `html5ever`.
                if text.is_empty() ||
                    !self.rest.starts_with([' ', '\t', '\n', '\x0c', '\r', '>']) ||
                    (text.ends_with('/') && self.rest.starts_with('>'))
                {
                    return None;
                }
                value = Cow::Borrowed(text);
            }
        } else if !self.rest.starts_with([' ', '\t', '\n', '\x0c', '\r', '>', '/']) {
            return None;
        } else if self
            .rest
            .trim_start_matches([' ', '\t', '\n', '\x0c', '\r'])
            .starts_with('=')
        {
            // `name = value` is allowed, but rare.
            return None;
        }
        self.output.attributes.push((name, value));
        Some(())
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

/// Sanderling: normalizes CR/CRLF newlines to LF per HTML5 input stream preprocessing without
/// decoding character references (used for comment data).
fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if !text.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut segment_start = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(&text[segment_start..i]);
            out.push('\n');
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            segment_start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[segment_start..]);
    Cow::Owned(out)
}

/// Sanderling: decodes a semicolon-terminated numeric or common named HTML5 character reference.
/// Rejects NUL, Windows-1252 C1 remappings (`0x80..=0x9F`), surrogates, out-of-range code points,
/// and unrecognized names so `html5ever` handles them.
fn decode_entity(entity: &str) -> Option<char> {
    if let Some(num) = entity.strip_prefix('#') {
        let codepoint = if let Some(hex) = num.strip_prefix(['x', 'X']) {
            if hex.is_empty() || hex.len() > 7 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if num.is_empty() || num.len() > 7 || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            u32::from_str_radix(num, 10).ok()?
        };
        return match codepoint {
            0x01..=0x7F | 0xA0..=0xD7FF | 0xE000..=0x10FFFF => char::from_u32(codepoint),
            _ => None,
        };
    }
    Some(match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{00A0}',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        "hellip" => '\u{2026}',
        "copy" => '\u{00A9}',
        "reg" => '\u{00AE}',
        "trade" => '\u{2122}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201C}',
        "rdquo" => '\u{201D}',
        "bull" => '\u{2022}',
        "middot" => '\u{00B7}',
        "times" => '\u{00D7}',
        "laquo" => '\u{00AB}',
        "raquo" => '\u{00BB}',
        "ensp" => '\u{2002}',
        "emsp" => '\u{2003}',
        "thinsp" => '\u{2009}',
        _ => return None,
    })
}

/// Replaces the most common character references and normalizes CR/CRLF newlines per HTML5
/// input stream preprocessing. Gives up on other references and on NUL.
fn decode(text: &str) -> Option<Cow<'_, str>> {
    if !text.bytes().any(|byte| matches!(byte, b'&' | b'\0' | b'\r')) {
        return Some(Cow::Borrowed(text));
    }
    if text.as_bytes().contains(&b'\0') {
        return None;
    }
    // Sanderling: single-pass CR/CRLF -> LF normalization + common/numeric character reference decoding.
    let mut decoded = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut segment_start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                decoded.push_str(&text[segment_start..i]);
                decoded.push('\n');
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                segment_start = i;
            },
            b'&' => {
                decoded.push_str(&text[segment_start..i]);
                let rest = &text[i + 1..];
                // All supported entities have length <= 9 (`#x` + 7 hex digits); search bytes directly
                // so the bounded slice never splits a multi-byte UTF-8 character.
                let limit = rest.len().min(10);
                let end = rest.as_bytes()[..limit].iter().position(|&b| b == b';')?;
                let ch = decode_entity(&rest[..end])?;
                decoded.push(ch);
                i += 1 + end + 1;
                segment_start = i;
            },
            _ => {
                i += 1;
            },
        }
    }
    decoded.push_str(&text[segment_start..]);
    Some(Cow::Owned(decoded))
}
