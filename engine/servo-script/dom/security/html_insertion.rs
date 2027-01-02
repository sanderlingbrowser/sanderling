/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `appendHTML()`, `beforeHTML()` and their relatives.
//!
//! See <https://html.spec.whatwg.org/multipage/#html-parsing-methods>.

use html5ever::{local_name, ns};
use js::context::JSContext;

use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::ShadowRootMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::Element;
use crate::dom::html::htmltemplateelement::HTMLTemplateElement;
use crate::dom::node::Node;
use crate::dom::security::sanitizer::{HTMLPlace, Sanitizer};
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::trustedtypes::trustedhtmlparseroptions::ParserOptions;

pub(crate) fn cannot_have_html(reason: &str) -> Error {
    Error::HierarchyRequest(Some(reason.into()))
}

fn is_html_element(element: &Element) -> bool {
    *element.local_name() == local_name!("html") && *element.namespace() == ns!(html)
}

/// Returns the node that gets what is inserted into `element`.
pub(crate) fn target_of(cx: &mut JSContext, element: &Element) -> DomRoot<Node> {
    match element.downcast::<HTMLTemplateElement>() {
        Some(template) => DomRoot::upcast(template.Content(cx)),
        None => DomRoot::from_ref(element.upcast()),
    }
}

/// An `html` element gets its `head` and `body` all at once or not at all.
pub(crate) fn ensure_can_add_html(element: &Element) -> ErrorResult {
    if is_html_element(element) {
        return Err(cannot_have_html("Cannot add to the html element"));
    }
    Ok(())
}

/// <https://html.spec.whatwg.org/multipage/#parent-for-html-insertion>
///
/// Returns the parent and the element in whose context to parse, or nothing without a parent.
pub(crate) fn parent_for_html_insertion(
    node: &Node,
) -> Fallible<Option<(DomRoot<Node>, DomRoot<Element>)>> {
    let Some(parent) = node.GetParentNode() else {
        return Ok(None);
    };
    let context = if let Some(element) = parent.downcast::<Element>() {
        ensure_can_add_html(element)?;
        if element.is::<HTMLTemplateElement>() {
            return Err(cannot_have_html("The parent is a template element"));
        }
        DomRoot::from_ref(element)
    } else if let Some(shadow_root) = parent.downcast::<ShadowRoot>() {
        shadow_root.Host()
    } else if let Some(host) = parent
        .downcast::<DocumentFragment>()
        .and_then(DocumentFragment::host)
    {
        host
    } else {
        return Err(cannot_have_html("The parent is not an element"));
    };
    Ok(Some((parent, context)))
}

pub(crate) fn insert_html_into_element(
    cx: &mut JSContext,
    element: &Element,
    html: DOMString,
    options: &ParserOptions,
    safe: bool,
    place: HTMLPlace<'_>,
) -> ErrorResult {
    if !matches!(place, HTMLPlace::All) {
        ensure_can_add_html(element)?;
    }
    let target = target_of(cx, element);
    Sanitizer::filter_and_insert_html(cx, &target, element, html, options, safe, place)
}

/// `place` has to be relative to `node`.
pub(crate) fn insert_html_beside(
    cx: &mut JSContext,
    node: &Node,
    html: DOMString,
    options: &ParserOptions,
    safe: bool,
    place: HTMLPlace<'_>,
) -> ErrorResult {
    let Some((parent, context)) = parent_for_html_insertion(node)? else {
        return Ok(());
    };
    Sanitizer::filter_and_insert_html(cx, &parent, &context, html, options, safe, place)
}

/// The methods of `NonDocumentTypeChildNode`, for its two implementations.
macro_rules! html_insertion_beside_node {
    () => {
        crate::dom::security::html_insertion::html_insertion_beside_node! {
            BeforeHTML, BeforeHTMLUnsafe, "Node beforeHTMLUnsafe",
            StreamBeforeHTML, StreamBeforeHTMLUnsafe, "Node streamBeforeHTMLUnsafe", Before;
            AfterHTML, AfterHTMLUnsafe, "Node afterHTMLUnsafe",
            StreamAfterHTML, StreamAfterHTMLUnsafe, "Node streamAfterHTMLUnsafe", After;
            ReplaceWithHTML, ReplaceWithHTMLUnsafe, "Node replaceWithHTMLUnsafe",
            StreamReplaceWithHTML, StreamReplaceWithHTMLUnsafe,
            "Node streamReplaceWithHTMLUnsafe", InsteadOf;
        }
    };
    ($(
        $safe:ident, $unsafe:ident, $sink:literal,
        $stream:ident, $stream_unsafe:ident, $stream_sink:literal, $place:ident;
    )*) => {
        $(
            /// <https://html.spec.whatwg.org/multipage/#html-parsing-methods>
            fn $safe(
                &self,
                cx: &mut js::context::JSContext,
                html: crate::dom::bindings::str::DOMString,
                options: &crate::dom::bindings::codegen::Bindings::SanitizerBinding::SetHTMLOptions,
            ) -> crate::dom::bindings::error::ErrorResult {
                let node = self.upcast::<Node>();
                crate::dom::security::html_insertion::insert_html_beside(
                    cx,
                    node,
                    html,
                    &options.into(),
                    true,
                    crate::dom::security::sanitizer::HTMLPlace::$place(node),
                )
            }

            /// <https://html.spec.whatwg.org/multipage/#html-parsing-methods>
            fn $unsafe(
                &self,
                cx: &mut js::context::JSContext,
                html: crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrString,
                options: crate::dom::bindings::codegen::UnionTypes::SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions,
            ) -> crate::dom::bindings::error::ErrorResult {
                let node = self.upcast::<Node>();
                let global = crate::dom::node::NodeTraits::owner_global(node);
                let (html, options) =
                    crate::dom::trustedtypes::trustedhtmlparseroptions::UnvettedParserOptions::from(
                        options,
                    )
                    .vet_with_html(cx, &global, html, $sink)?;
                crate::dom::security::html_insertion::insert_html_beside(
                    cx,
                    node,
                    html,
                    &options,
                    false,
                    crate::dom::security::sanitizer::HTMLPlace::$place(node),
                )
            }

            /// <https://html.spec.whatwg.org/multipage/#html-streaming-methods>
            fn $stream(
                &self,
                cx: &mut js::context::JSContext,
                options: &crate::dom::bindings::codegen::Bindings::SanitizerBinding::SetHTMLOptions,
            ) -> crate::dom::bindings::error::Fallible<
                crate::dom::bindings::root::DomRoot<crate::dom::types::WritableStream>,
            > {
                crate::dom::htmlstreamparser::stream_html_beside(
                    cx,
                    self.upcast::<Node>(),
                    &options.into(),
                    true,
                    crate::dom::htmlstreamparser::StreamPlace::$place,
                )
            }

            /// <https://html.spec.whatwg.org/multipage/#html-streaming-methods>
            fn $stream_unsafe(
                &self,
                cx: &mut js::context::JSContext,
                options: crate::dom::bindings::codegen::UnionTypes::SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions,
            ) -> crate::dom::bindings::error::Fallible<
                crate::dom::bindings::root::DomRoot<crate::dom::types::WritableStream>,
            > {
                let node = self.upcast::<Node>();
                let global = crate::dom::node::NodeTraits::owner_global(node);
                let (options, _) =
                    crate::dom::trustedtypes::trustedhtmlparseroptions::UnvettedParserOptions::from(
                        options,
                    )
                    .vet(cx, &global, $stream_sink)?;
                crate::dom::htmlstreamparser::stream_html_beside(
                    cx,
                    node,
                    &options,
                    false,
                    crate::dom::htmlstreamparser::StreamPlace::$place,
                )
            }
        )*
    };
}
pub(crate) use html_insertion_beside_node;
