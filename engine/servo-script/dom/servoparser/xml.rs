/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, expect(crown::unrooted_must_root))]

use std::cell::Cell;

use markup5ever::TokenizerResult;
use script_bindings::trace::CustomTraceable;
use servo_url::ServoUrl;
use script_bindings::script_runtime::temp_cx;
use xml5ever::buffer_queue::BufferQueue;
use xml5ever::tokenizer::XmlTokenizer;
use xml5ever::tree_builder::XmlTreeBuilder;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::document::Document;
use crate::dom::html::htmlscriptelement::HTMLScriptElement;
use crate::dom::node::Node;
use crate::dom::servoparser::well_formed::WellFormed;
use crate::dom::servoparser::{ParsingAlgorithm, Sink};
use crate::dom::svg::svgscriptelement::SVGScriptElement;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Tokenizer {
    #[ignore_malloc_size_of = "Defined in xml5ever"]
    inner: XmlTokenizer<WellFormed<XmlTreeBuilder<Dom<Node>, Sink>>>,
    /// Sanderling: whether the text has begun, so that a byte order mark can only be a character.
    has_begun: Cell<bool>,
}

impl Tokenizer {
    pub(crate) fn new(document: &Document, url: ServoUrl) -> Self {
        let sink = Sink {
            base_url: url,
            document: Dom::from_ref(document),
            current_line: Cell::new(1),
            script: Default::default(),
            open_svg_style: Default::default(),
            open_svg_script: Default::default(),
            parsing_algorithm: ParsingAlgorithm::Normal,
            custom_element_reaction_stack: document.custom_element_reaction_stack(),
            patches: Default::default(),
            is_xml: true,
            has_null_registries: Cell::new(false),
        };

        let tb = XmlTreeBuilder::new(sink, Default::default());
        let tok = XmlTokenizer::new(WellFormed::new(tb), Default::default());

        Tokenizer {
            inner: tok,
            has_begun: Cell::new(false),
        }
    }

    pub(crate) fn feed(&self, input: &BufferQueue) -> TokenizerResult<DomRoot<HTMLScriptElement>> {
        if !self.has_begun.get() &&
            let Some(first) = input.peek()
        {
            self.has_begun.set(true);
            if first == '\u{feff}' {
                input.next();
            }
        }
        loop {
            match self.inner.run(input) {
                TokenizerResult::Done => return TokenizerResult::Done,
                TokenizerResult::Script(handle) => {
                    // Apparently the parser can sometimes create <script> elements without a namespace, resulting
                    // in them not being HTMLScriptElements.
                    if let Some(script) = handle.downcast::<HTMLScriptElement>() {
                        return TokenizerResult::Script(DomRoot::from_ref(script));
                    }
                    if let Some(script) = handle.downcast::<SVGScriptElement>() {
                        #[expect(unsafe_code)]
                        // TODO: https://github.com/servo/servo/issues/42839
                        let mut cx = unsafe { temp_cx() };
                        return TokenizerResult::Script(script.runner_for_parser(&mut cx));
                    }
                },
                TokenizerResult::EncodingIndicator(encoding) => {
                    return TokenizerResult::EncodingIndicator(encoding);
                },
            }
        }
    }

    pub(crate) fn end(&self) {
        self.inner.end()
    }

    /// What made it impossible to read the document, if anything.
    pub(crate) fn mistake(&self) -> Option<&'static str> {
        self.inner.sink.mistake()
    }

    pub(crate) fn url(&self) -> &ServoUrl {
        &self.inner.sink.sink.sink.base_url
    }

    pub(crate) fn get_current_line(&self) -> u32 {
        self.inner.sink.sink.sink.current_line.get() as u32
    }
}
