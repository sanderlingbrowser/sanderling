/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, expect(crown::unrooted_must_root))]

use std::cell::Cell;
use std::io;

use html5ever::buffer_queue::BufferQueue;
use html5ever::serialize::TraversalScope::IncludeNode;
use html5ever::serialize::{AttrRef, Serialize, Serializer, TraversalScope};
use html5ever::tokenizer::{Tokenizer as HtmlTokenizer, TokenizerOpts};
use html5ever::tree_builder::{QuirksMode as HTML5EverQuirksMode, TreeBuilder, TreeBuilderOpts};
use html5ever::{QualName, local_name, ns};
use js::context::{JSContext, NoGC};
use markup5ever::TokenizerResult;
use script_bindings::script_runtime::temp_cx;
use script_bindings::trace::CustomTraceable;
use servo_url::ServoUrl;
use smallvec::SmallVec;
use style::attr::AttrValue;
use style::context::QuirksMode as StyleContextQuirksMode;
use xml5ever::LocalName;

use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::ShadowRootMode;
use crate::dom::bindings::codegen::GenericBindings::ShadowRootBinding::ShadowRoot_Binding::ShadowRootMethods;
use crate::dom::bindings::inheritance::{Castable, CharacterDataTypeId, NodeTypeId};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::documenttype::DocumentType;
use crate::dom::element::Element;
use crate::dom::html::htmlscriptelement::HTMLScriptElement;
use crate::dom::html::htmltemplateelement::HTMLTemplateElement;
use crate::dom::node::Node;
use crate::dom::processinginstruction::ProcessingInstruction;
use crate::dom::servoparser::{ParsingAlgorithm, Sink};
use crate::dom::shadowroot::shadowroot::ShadowRoot;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Tokenizer {
    #[ignore_malloc_size_of = "Defined in html5ever"]
    inner: HtmlTokenizer<TreeBuilder<Dom<Node>, Sink>>,
}

impl Tokenizer {
    pub(crate) fn new(
        document: &Document,
        url: ServoUrl,
        fragment_context: Option<super::FragmentContext>,
        parsing_algorithm: ParsingAlgorithm,
    ) -> Self {
        let custom_element_reaction_stack = document.custom_element_reaction_stack();
        let sink = Sink {
            base_url: url,
            document: Dom::from_ref(document),
            current_line: Cell::new(1),
            script: Default::default(),
            open_svg_style: Default::default(),
            parsing_algorithm,
            custom_element_reaction_stack,
        };

        let quirks_mode = match document.quirks_mode() {
            StyleContextQuirksMode::Quirks => HTML5EverQuirksMode::Quirks,
            StyleContextQuirksMode::LimitedQuirks => HTML5EverQuirksMode::LimitedQuirks,
            StyleContextQuirksMode::NoQuirks => HTML5EverQuirksMode::NoQuirks,
        };

        let options = TreeBuilderOpts {
            scripting_enabled: document.scripting_enabled(),
            iframe_srcdoc: document.url().as_str() == "about:srcdoc",
            quirks_mode,
            ..Default::default()
        };

        let inner = if let Some(fragment_context) = fragment_context {
            let tree_builder = TreeBuilder::new_for_fragment(
                sink,
                Dom::from_ref(fragment_context.context_elem),
                fragment_context.form_elem.map(Dom::from_ref),
                options,
            );

            let tokenizer_options = TokenizerOpts {
                initial_state: Some(tree_builder.tokenizer_state_for_context_elem(
                    fragment_context.context_element_allows_scripting,
                )),
                ..Default::default()
            };

            HtmlTokenizer::new(tree_builder, tokenizer_options)
        } else {
            HtmlTokenizer::new(TreeBuilder::new(sink, options), Default::default())
        };

        Tokenizer { inner }
    }

    pub(crate) fn feed(&self, input: &BufferQueue) -> TokenizerResult<DomRoot<HTMLScriptElement>> {
        match self.inner.feed(input) {
            TokenizerResult::Done => TokenizerResult::Done,
            TokenizerResult::Script(script) => {
                TokenizerResult::Script(DomRoot::from_ref(script.downcast().unwrap()))
            },
            TokenizerResult::EncodingIndicator(encoding) => {
                TokenizerResult::EncodingIndicator(encoding)
            },
        }
    }

    pub(crate) fn end(&self) {
        self.inner.end();
    }

    pub(crate) fn url(&self) -> &ServoUrl {
        &self.inner.sink.sink.base_url
    }

    pub(crate) fn set_plaintext_state(&self) {
        self.inner.set_plaintext_state();
    }

    pub(crate) fn get_current_line(&self) -> u32 {
        self.inner.sink.sink.current_line.get() as u32
    }
}

/// <https://html.spec.whatwg.org/multipage/#html-fragment-serialisation-algorithm>
fn start_element<S: Serializer>(element: &Element, serializer: &mut S) -> io::Result<()> {
    let name = QualName::new(
        None,
        element.namespace().clone(),
        element.local_name().clone(),
    );

    let mut attributes = vec![];

    // The "is" value of an element is treated as if it was an attribute and it is serialized before all
    // other attributes. If the element already has an "is" attribute then the "is" value is ignored.
    if !element.has_attribute(&LocalName::from("is")) &&
        let Some(is_value) = element.get_is()
    {
        let qualified_name = QualName::new(None, ns!(), LocalName::from("is"));

        attributes.push((qualified_name, AttrValue::String(is_value.to_string())));
    }

    // Collect all the "normal" attributes
    attributes.extend(element.attrs().borrow().iter().map(|attr| {
        let qname = QualName::new(None, attr.namespace().clone(), attr.local_name().clone());
        let value = attr.value().clone();
        (qname, value)
    }));

    let attr_refs = attributes.iter().map(|(qname, value)| {
        let ar: AttrRef = (qname, &**value);
        ar
    });
    serializer.start_elem(name, attr_refs)?;
    Ok(())
}

enum SerializationCommand {
    OpenElement(DomRoot<Element>),
    CloseElement(QualName),
    SerializeNonelement(DomRoot<Node>),
    SerializeShadowRoot(DomRoot<ShadowRoot>),
}

struct SerializationIterator {
    stack: Vec<SerializationCommand>,

    /// Whether or not shadow roots should be serialized
    serialize_shadow_roots: bool,

    /// List of shadow root objects that should be serialized
    shadow_roots: Vec<DomRoot<ShadowRoot>>,
}

impl SerializationIterator {
    fn new(
        cx: &mut js::context::JSContext,
        node: &Node,
        skip_first: bool,
        serialize_shadow_roots: bool,
        shadow_roots: Vec<DomRoot<ShadowRoot>>,
    ) -> SerializationIterator {
        let mut ret = SerializationIterator {
            stack: vec![],
            serialize_shadow_roots,
            shadow_roots,
        };
        if skip_first || node.is::<DocumentFragment>() || node.is::<Document>() {
            ret.handle_node_contents(cx, node);
        } else {
            ret.push_node(node);
        }
        ret
    }

    fn handle_node_contents(&mut self, cx: &mut js::context::JSContext, node: &Node) {
        if node.downcast::<Element>().is_some_and(Element::is_void) {
            return;
        }

        if let Some(template_element) = node.downcast::<HTMLTemplateElement>() {
            for child in template_element.Content(cx).upcast::<Node>().rev_children() {
                self.push_node(&child);
            }
        } else {
            for child in node.rev_children() {
                self.push_node(&child);
            }
        }

        if let Some(shadow_root) = node.downcast::<Element>().and_then(Element::shadow_root) {
            let should_be_serialized = (self.serialize_shadow_roots && shadow_root.Serializable()) ||
                self.shadow_roots.contains(&shadow_root);
            if !shadow_root.is_user_agent_widget() && should_be_serialized {
                self.stack
                    .push(SerializationCommand::SerializeShadowRoot(shadow_root));
            }
        }
    }

    fn push_node(&mut self, node: &Node) {
        let Some(element) = node.downcast::<Element>() else {
            self.stack.push(SerializationCommand::SerializeNonelement(
                DomRoot::from_ref(node),
            ));
            return;
        };

        self.stack
            .push(SerializationCommand::OpenElement(DomRoot::from_ref(
                element,
            )));
    }
}

impl Iterator for SerializationIterator {
    type Item = SerializationCommand;

    #[expect(unsafe_code)]
    fn next(&mut self) -> Option<SerializationCommand> {
        // TODO: https://github.com/servo/servo/issues/42839
        let mut cx = unsafe { temp_cx() };
        let cx = &mut cx;
        let res = self.stack.pop()?;

        match &res {
            SerializationCommand::OpenElement(element) => {
                let name = QualName::new(
                    None,
                    element.namespace().clone(),
                    element.local_name().clone(),
                );
                self.stack.push(SerializationCommand::CloseElement(name));
                self.handle_node_contents(cx, element.upcast());
            },
            SerializationCommand::SerializeShadowRoot(shadow_root) => {
                self.stack
                    .push(SerializationCommand::CloseElement(QualName::new(
                        None,
                        ns!(),
                        local_name!("template"),
                    )));
                self.handle_node_contents(cx, shadow_root.upcast());
            },
            _ => {},
        }

        Some(res)
    }
}

/// Sanderling: maximum nesting depth handled by the recursive fast HTML5 serializer before
/// falling back to the heap-stack `SerializationIterator` + `HtmlSerializer`.
const MAX_FAST_SERIALIZE_DEPTH: usize = 256;

/// Sanderling: HTML namespace elements whose direct text children are serialized unescaped
/// (matching `html5ever::serialize::HtmlSerializer` with `SerializeOpts::default()`, where
/// `scripting_enabled` is `true`).
#[inline]
fn is_raw_text_html_tag(local: &LocalName) -> bool {
    matches!(
        *local,
        local_name!("style") |
            local_name!("script") |
            local_name!("xmp") |
            local_name!("iframe") |
            local_name!("noembed") |
            local_name!("noframes") |
            local_name!("plaintext") |
            local_name!("noscript")
    )
}

/// Sanderling: append HTML text node data with WHATWG escaping (`&`, `<`, `>`, U+00A0).
/// Uses a pure read-only byte scan so clean text is copied in a single bulk `push_str`.
#[inline]
fn push_escaped_text(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut scan = 0;
    while let Some(rel) = bytes[scan..]
        .iter()
        .position(|&b| matches!(b, b'&' | b'<' | b'>' | 0xC2))
    {
        let pos = scan + rel;
        let replacement = match bytes[pos] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            0xC2 => {
                if bytes.get(pos + 1) == Some(&0xA0) {
                    out.push_str(&text[start..pos]);
                    out.push_str("&nbsp;");
                    start = pos + 2;
                    scan = start;
                } else {
                    scan = pos + 1;
                }
                continue;
            },
            _ => unreachable!(),
        };
        out.push_str(&text[start..pos]);
        out.push_str(replacement);
        start = pos + 1;
        scan = start;
    }
    if start < bytes.len() {
        out.push_str(&text[start..]);
    }
}

/// Sanderling: append HTML attribute value with WHATWG / html5ever 0.40 escaping
/// (`&`, `"`, `<`, `>`, U+00A0). Clean values are copied in a single bulk `push_str`.
#[inline]
fn push_escaped_attr(out: &mut String, value: &str) {
    let bytes = value.as_bytes();
    let mut start = 0;
    let mut scan = 0;
    while let Some(rel) = bytes[scan..]
        .iter()
        .position(|&b| matches!(b, b'&' | b'"' | b'<' | b'>' | 0xC2))
    {
        let pos = scan + rel;
        let replacement = match bytes[pos] {
            b'&' => "&amp;",
            b'"' => "&quot;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            0xC2 => {
                if bytes.get(pos + 1) == Some(&0xA0) {
                    out.push_str(&value[start..pos]);
                    out.push_str("&nbsp;");
                    start = pos + 2;
                    scan = start;
                } else {
                    scan = pos + 1;
                }
                continue;
            },
            _ => unreachable!(),
        };
        out.push_str(&value[start..pos]);
        out.push_str(replacement);
        start = pos + 1;
        scan = start;
    }
    if start < bytes.len() {
        out.push_str(&value[start..]);
    }
}

fn serialize_children_fast(
    no_gc: &NoGC,
    parent: &Node,
    raw_text: bool,
    depth: usize,
    out: &mut String,
) -> bool {
    let mut child = parent.get_first_child_unrooted(no_gc);
    while let Some(node) = child {
        if !serialize_node_fast(no_gc, &node, raw_text, depth, out) {
            return false;
        }
        child = node.get_next_sibling_unrooted(no_gc);
    }
    true
}

fn serialize_node_fast(
    no_gc: &NoGC,
    node: &Node,
    raw_text: bool,
    depth: usize,
    out: &mut String,
) -> bool {
    match node.type_id() {
        NodeTypeId::Element(_) => {
            let element = node.downcast::<Element>().unwrap();
            serialize_element_fast(no_gc, element, depth, out)
        },
        NodeTypeId::CharacterData(CharacterDataTypeId::Text(_)) => {
            let cdata = node.downcast::<CharacterData>().unwrap();
            let data = cdata.data();
            if raw_text {
                out.push_str(&data);
            } else {
                push_escaped_text(out, &data);
            }
            true
        },
        NodeTypeId::CharacterData(CharacterDataTypeId::Comment) => {
            let cdata = node.downcast::<CharacterData>().unwrap();
            out.push_str("<!--");
            out.push_str(&cdata.data());
            out.push_str("-->");
            true
        },
        NodeTypeId::DocumentType => {
            let doctype = node.downcast::<DocumentType>().unwrap();
            out.push_str("<!DOCTYPE ");
            out.push_str(&doctype.name().str());
            out.push('>');
            true
        },
        NodeTypeId::CharacterData(CharacterDataTypeId::ProcessingInstruction) => {
            let pi = node.downcast::<ProcessingInstruction>().unwrap();
            let data = pi.upcast::<CharacterData>().data();
            out.push_str("<?");
            out.push_str(&pi.target().str());
            out.push(' ');
            out.push_str(&data);
            out.push('>');
            true
        },
        NodeTypeId::DocumentFragment(_) | NodeTypeId::Attr => true,
        NodeTypeId::Document(_) => false,
    }
}

fn serialize_element_fast(
    no_gc: &NoGC,
    element: &Element,
    depth: usize,
    out: &mut String,
) -> bool {
    if depth >= MAX_FAST_SERIALIZE_DEPTH || element.is::<HTMLTemplateElement>() {
        return false;
    }

    let ns = element.namespace();
    if !matches!(*ns, ns!(html) | ns!(mathml) | ns!(svg)) {
        return false;
    }

    let local = element.local_name();
    out.push('<');
    out.push_str(local);

    // The "is" value of an element is treated as if it was an attribute and serialized before all
    // other attributes. If the element already has an "is" attribute then the "is" value is ignored.
    if let Some(is_value) = element.get_is() &&
        !element.has_attribute(&LocalName::from("is"))
    {
        out.push_str(" is=\"");
        push_escaped_attr(out, &is_value);
        out.push('"');
    }

    {
        let attrs = element.attrs().borrow();
        for attr in attrs.iter() {
            out.push(' ');
            match *attr.namespace() {
                ns!() => {},
                ns!(xml) => out.push_str("xml:"),
                ns!(xmlns) => {
                    if *attr.local_name() != local_name!("xmlns") {
                        out.push_str("xmlns:");
                    }
                },
                ns!(xlink) => out.push_str("xlink:"),
                _ => return false,
            }
            out.push_str(attr.local_name());
            out.push_str("=\"");
            push_escaped_attr(out, attr.value().as_ref());
            out.push('"');
        }
    }

    out.push('>');

    if element.is_void() {
        return true;
    }

    let child_raw_text = *ns == ns!(html) && is_raw_text_html_tag(local);
    if !serialize_children_fast(no_gc, element.upcast(), child_raw_text, depth + 1, out) {
        return false;
    }

    out.push_str("</");
    out.push_str(local);
    out.push('>');
    true
}

/// Sanderling: zero-root direct-to-`String` HTML5 serializer avoiding `DomRoot`s, `temp_cx()`,
/// per-element attribute `Vec` / `QualName` / `AttrValue` cloning, and UTF-8 revalidation.
/// Returns `None` to fall back to `html5ever::serialize::HtmlSerializer` for shadow roots,
/// nested `<template>` elements, non-standard namespaces, or trees deeper than
/// `MAX_FAST_SERIALIZE_DEPTH`.
pub(crate) fn serialize_html_fast(
    cx: &mut JSContext,
    node: &Node,
    traversal_scope: &TraversalScope,
    serialize_shadow_roots: bool,
    shadow_roots: &[DomRoot<ShadowRoot>],
) -> Option<String> {
    if serialize_shadow_roots || !shadow_roots.is_empty() {
        return None;
    }

    let (skip_first, initial_raw_text) = match traversal_scope {
        IncludeNode => (
            node.is::<DocumentFragment>() || node.is::<Document>(),
            false,
        ),
        TraversalScope::ChildrenOnly(None) => (true, false),
        TraversalScope::ChildrenOnly(Some(qname)) => {
            if !matches!(qname.ns, ns!(html) | ns!(mathml) | ns!(svg)) {
                return None;
            }
            (true, is_raw_text_html_tag(&qname.local))
        },
    };

    // Resolve root `<template>` contents before entering the `NoGC` unrooted walk.
    let template_content;
    let root_node: &Node = if skip_first {
        if node.downcast::<Element>().is_some_and(Element::is_void) {
            return Some(String::new());
        }
        if let Some(template) = node.downcast::<HTMLTemplateElement>() {
            template_content = template.Content(cx);
            template_content.upcast()
        } else {
            node
        }
    } else {
        node
    };

    let no_gc = cx.no_gc();
    if skip_first && root_node.get_first_child_unrooted(no_gc).is_none() {
        return Some(String::new());
    }

    let mut out = String::with_capacity(64);
    let ok = if skip_first {
        serialize_children_fast(no_gc, root_node, initial_raw_text, 0, &mut out)
    } else {
        serialize_node_fast(no_gc, root_node, initial_raw_text, 0, &mut out)
    };
    ok.then_some(out)
}

/// <https://html.spec.whatwg.org/multipage/#html-fragment-serialisation-algorithm>
pub(crate) fn serialize_html_fragment<S: Serializer>(
    cx: &mut js::context::JSContext,
    node: &Node,
    serializer: &mut S,
    traversal_scope: TraversalScope,
    serialize_shadow_roots: bool,
    shadow_roots: Vec<DomRoot<ShadowRoot>>,
) -> io::Result<()> {
    let iter = SerializationIterator::new(
        cx,
        node,
        traversal_scope != IncludeNode,
        serialize_shadow_roots,
        shadow_roots,
    );

    for cmd in iter {
        match cmd {
            SerializationCommand::OpenElement(n) => {
                start_element(&n, serializer)?;
            },
            SerializationCommand::CloseElement(name) => {
                serializer.end_elem(name)?;
            },
            SerializationCommand::SerializeNonelement(n) => match n.type_id() {
                NodeTypeId::DocumentType => {
                    let doctype = n.downcast::<DocumentType>().unwrap();
                    serializer.write_doctype(&doctype.name().str())?;
                },

                NodeTypeId::CharacterData(CharacterDataTypeId::Text(_)) => {
                    let cdata = n.downcast::<CharacterData>().unwrap();
                    serializer.write_text(&cdata.data())?;
                },

                NodeTypeId::CharacterData(CharacterDataTypeId::Comment) => {
                    let cdata = n.downcast::<CharacterData>().unwrap();
                    serializer.write_comment(&cdata.data())?;
                },

                NodeTypeId::CharacterData(CharacterDataTypeId::ProcessingInstruction) => {
                    let pi = n.downcast::<ProcessingInstruction>().unwrap();
                    let data = pi.upcast::<CharacterData>().data();
                    serializer.write_processing_instruction(&pi.target().str(), &data)?;
                },

                NodeTypeId::DocumentFragment(_) | NodeTypeId::Attr => {},

                NodeTypeId::Document(_) => panic!("Can't serialize Document node itself"),
                NodeTypeId::Element(_) => panic!("Element shouldn't appear here"),
            },
            SerializationCommand::SerializeShadowRoot(shadow_root) => {
                // Shadow roots are serialized as template elements with a fixed set of
                // attributes. Because these template elements don't actually exist in the DOM
                // we have to make up a vector of attributes ourselves.
                let mut attributes: SmallVec<[(QualName, &str); 4]> = SmallVec::new();
                let mut push_attribute = |name, value| {
                    let qualified_name = QualName::new(None, ns!(), LocalName::from(name));
                    attributes.push((qualified_name, value))
                };

                let mode = if shadow_root.Mode() == ShadowRootMode::Open {
                    "open"
                } else {
                    "closed"
                };
                push_attribute("shadowrootmode", mode);

                if shadow_root.DelegatesFocus() {
                    push_attribute("shadowrootdelegatesfocus", "");
                }

                if shadow_root.Serializable() {
                    push_attribute("shadowrootserializable", "");
                }

                if shadow_root.Clonable() {
                    push_attribute("shadowrootclonable", "");
                }

                let name = QualName::new(None, ns!(), local_name!("template"));
                serializer.start_elem(name, attributes.iter().map(|(a, b)| (a, *b)))?;
            },
        }
    }

    Ok(())
}

pub(crate) struct HtmlSerialize<'a> {
    node: &'a Node,
}

impl<'a> HtmlSerialize<'a> {
    pub(crate) fn new(node: &'a Node) -> HtmlSerialize<'a> {
        HtmlSerialize { node }
    }
}

impl Serialize for HtmlSerialize<'_> {
    #[expect(unsafe_code)]
    fn serialize<S>(&self, serializer: &mut S, traversal_scope: TraversalScope) -> io::Result<()>
    where
        S: Serializer,
    {
        // TODO: https://github.com/servo/servo/issues/42839
        let mut cx = unsafe { temp_cx() };
        let cx = &mut cx;
        serialize_html_fragment(cx, self.node, serializer, traversal_scope, false, vec![])
    }
}
