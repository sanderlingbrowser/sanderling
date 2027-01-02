/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: finds the mistakes that make XML unreadable for other browsers.
//!
//! xml5ever repairs mistakes, as an HTML parser does. The XML specification does not allow that:
//! a parser has to stop at the first one. Pages rely on it, because this is how they find out
//! whether a text is XML.

use std::cell::{Cell, RefCell};

use html5ever::{LocalName, QualName};
use js::jsapi::JSTracer;
use script_bindings::trace::CustomTraceable;
use xml5ever::tokenizer::{ProcessResult, Tag, TagKind, Token, TokenSink};

/// Stands for a byte that could not be decoded. It is not a character that XML allows, so a
/// document that has it is not well-formed either way.
pub(super) const UNDECODABLE: char = '\u{FFFF}';

/// Passes tokens on to the tree builder up to the first mistake, and none after it.
///
/// Not every mistake is found. Some are left alone because xml5ever does not read the
/// declarations in a document type, so it can take a correct document for a wrong one:
/// unknown entities, and text before the root element.
#[derive(MallocSizeOf)]
pub(super) struct WellFormed<Sink> {
    #[ignore_malloc_size_of = "Defined in xml5ever"]
    pub(super) sink: Sink,
    #[ignore_malloc_size_of = "Defined in html5ever"]
    open_elements: RefCell<Vec<QualName>>,
    /// The prefixes that the open elements declare, each with the number of elements around that.
    #[ignore_malloc_size_of = "Defined in html5ever"]
    prefixes: RefCell<Vec<(usize, LocalName)>>,
    has_root: Cell<bool>,
    has_doctype: Cell<bool>,
    /// The tokenizer has met a character that does not belong there. What comes next decides
    /// whether this is a mistake.
    after_bad_character: Cell<bool>,
    mistake: Cell<Option<&'static str>>,
}

/// Whether this can be a name or a part of one. Only ASCII characters are looked at.
pub(super) fn is_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let is_start = |byte: u8| byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii();
    bytes.first().is_some_and(|&first| is_start(first)) &&
        bytes.last() != Some(&b':') &&
        bytes[1..].iter().all(|&byte| {
            is_start(byte) || byte.is_ascii_digit() || matches!(byte, b'-' | b'.' | b':')
        })
}

impl<Sink> WellFormed<Sink> {
    pub(super) fn new(sink: Sink) -> Self {
        Self {
            sink,
            open_elements: Default::default(),
            prefixes: Default::default(),
            has_root: Default::default(),
            has_doctype: Default::default(),
            after_bad_character: Default::default(),
            mistake: Default::default(),
        }
    }

    /// The first mistake in what has been read so far.
    pub(super) fn mistake(&self) -> Option<&'static str> {
        self.mistake.get()
    }

    /// Looks at the names in a start tag that has `depth` elements around it.
    fn check_names(&self, tag: &Tag, depth: usize) -> Option<&'static str> {
        const BAD_NAME: &str = "A name in a tag has a character that does not belong there.";

        let mut prefixes = self.prefixes.borrow_mut();
        for attribute in &tag.attrs {
            let name = &attribute.name;
            if !is_name(&name.local) {
                return Some(BAD_NAME);
            }
            if name.prefix.as_deref() == Some("xmlns") {
                if attribute.value.is_empty() {
                    return Some("A prefix is declared without a namespace.");
                }
                prefixes.push((depth, name.local.clone()));
            }
        }
        // Declarations in a document type can add more of them.
        let knows_prefixes = !self.has_doctype.get();
        let names = tag.attrs.iter().map(|attribute| &attribute.name);
        for name in names.chain([&tag.name]) {
            let Some(prefix) = name.prefix.as_deref() else {
                continue;
            };
            if !is_name(prefix) {
                return Some(BAD_NAME);
            }
            if knows_prefixes &&
                !matches!(prefix, "xml" | "xmlns") &&
                !prefixes.iter().any(|(_, known)| **known == *prefix)
            {
                return Some("The prefix of a name is not declared.");
            }
        }
        drop(prefixes);
        if !is_name(&tag.name.local) {
            return Some(BAD_NAME);
        }
        if tag.kind == TagKind::EmptyTag {
            self.forget_prefixes(depth);
        }
        None
    }

    /// Only the prefixes of the outer `depth` elements are left.
    fn forget_prefixes(&self, depth: usize) {
        let mut prefixes = self.prefixes.borrow_mut();
        while prefixes.last().is_some_and(|(around, _)| *around >= depth) {
            prefixes.pop();
        }
    }

    /// Looks at the next token, and returns what is wrong with it.
    fn check(&self, token: &Token) -> Option<&'static str> {
        let mut open_elements = self.open_elements.borrow_mut();
        let after_bad_character = self.after_bad_character.replace(false);
        match token {
            Token::Tag(tag) => {
                if tag
                    .attrs
                    .iter()
                    .any(|attribute| attribute.value.contains(UNDECODABLE))
                {
                    return Some("There are bytes that are not text in the encoding of the page.");
                }
                if after_bad_character && (!open_elements.is_empty() || !self.has_doctype.get()) {
                    return Some("There is a character in a tag that does not belong there.");
                }
                match tag.kind {
                    TagKind::StartTag | TagKind::EmptyTag => {
                        if let Some(mistake) = self.check_names(tag, open_elements.len()) {
                            return Some(mistake);
                        }
                        if open_elements.is_empty() && self.has_root.replace(true) {
                            return Some("There is more than one root element.");
                        }
                        if tag.kind == TagKind::StartTag {
                            open_elements.push(tag.name.clone());
                        }
                        None
                    },
                    TagKind::EndTag => {
                        let start = open_elements.pop();
                        self.forget_prefixes(open_elements.len());
                        (start.as_ref() != Some(&tag.name))
                            .then_some("An end tag does not match the start tag before it.")
                    },
                    TagKind::ShortTag => Some("An end tag has no name."),
                }
            },
            Token::Characters(text) => {
                if text.contains(UNDECODABLE) {
                    return Some("There are bytes that are not text in the encoding of the page.");
                }
                if open_elements.is_empty() {
                    // With a document type, this can be the rest of the declarations in it.
                    let is_known = self.has_root.get() || !self.has_doctype.get();
                    return (is_known && text.contains(|c| !matches!(c, ' ' | '\t' | '\r' | '\n')))
                        .then_some("There is text outside of the root element.");
                }
                (after_bad_character && text.starts_with('<'))
                    .then_some("A \"<\" does not start a tag. Write it as \"&lt;\".")
            },
            Token::Comment(_) => (after_bad_character && !open_elements.is_empty())
                .then_some("A comment is not written correctly."),
            Token::Doctype(_) => {
                self.has_doctype.set(true);
                None
            },
            Token::EndOfFile => {
                if !open_elements.is_empty() {
                    Some("The text ends before the last element does.")
                } else if !self.has_root.get() {
                    Some("There is no root element.")
                } else {
                    None
                }
            },
            Token::ParseError(error) => match &**error {
                "Bad character" => {
                    self.after_bad_character.set(true);
                    None
                },
                "Duplicate attribute" => Some("A tag has the same attribute twice."),
                "Attributes on an end tag" | "Unexpected element in tag name" => {
                    Some("An end tag has more in it than a name.")
                },
                "Unexpected EOF" => Some("The text ends in the middle of a tag or a comment."),
                _ => None,
            },
            Token::ProcessingInstruction(_) | Token::NullCharacter => None,
        }
    }
}

#[expect(unsafe_code)]
unsafe impl<Sink: CustomTraceable> CustomTraceable for WellFormed<Sink> {
    unsafe fn trace(&self, tracer: *mut JSTracer) {
        // Nothing else in here refers to objects of the page.
        unsafe { self.sink.trace(tracer) };
    }
}

impl<Sink: TokenSink> TokenSink for WellFormed<Sink> {
    type Handle = Sink::Handle;

    fn process_token(&self, token: Token) -> ProcessResult<Self::Handle> {
        if self.mistake.get().is_none() {
            self.mistake.set(self.check(&token));
        }
        if self.mistake.get().is_some() {
            // The tree builder still has to hear about the end.
            if token != Token::EndOfFile {
                return ProcessResult::Continue;
            }
        }
        self.sink.process_token(token)
    }

    fn end(&self) {
        self.sink.end()
    }
}
