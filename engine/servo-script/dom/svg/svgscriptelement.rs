/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::str::DOMString;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGScriptElementBinding::SVGScriptElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{
    AttributeMutation, Element, ElementCreator, reflect_cross_origin_attribute,
    reflect_referrer_policy_attribute, set_cross_origin_attribute,
};
use crate::dom::html::htmlscriptelement::HTMLScriptElement;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{ChildrenMutation, CloneChildrenFlag, Node, NodeTraits};
use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::svg::svgelement::SVGElement;
use crate::runtime::script_runtime::IntroductionType;

/// Sanderling: runs its script with the help of an `HTMLScriptElement` that is in no tree, as the
/// rules for both are the same. Without need, there is none.
/// <https://svgwg.org/svg2-draft/interact.html#ScriptElement>
#[dom_struct]
pub(crate) struct SVGScriptElement {
    svgelement: SVGElement,
    href: MutNullableDom<SVGAnimatedString>,
    runner: MutNullableDom<HTMLScriptElement>,
    /// Whether the parser may still add text to it.
    is_being_read: Cell<bool>,
    /// The line of the document where it is, if the parser made it.
    line: Option<u64>,
}

/// The address of the script that an SVG `<script>` stands for, if it is not in its text.
pub(crate) fn script_address(element: &Element) -> Option<String> {
    element
        .get_attribute_string_value(&local_name!("href"))
        .or_else(|| {
            element.get_attribute_string_value_with_namespace(&ns!(xlink), &local_name!("href"))
        })
}

impl SVGScriptElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        creator: ElementCreator,
    ) -> SVGScriptElement {
        let is_from_parser = creator.is_parser_created();
        SVGScriptElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            href: Default::default(),
            runner: Default::default(),
            is_being_read: Cell::new(is_from_parser),
            line: is_from_parser.then(|| creator.return_line_number()),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
        creator: ElementCreator,
    ) -> DomRoot<SVGScriptElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGScriptElement::new_inherited(
                local_name, prefix, document, creator,
            )),
            document,
            proto,
        )
    }

    fn runner(&self, cx: &mut JSContext) -> DomRoot<HTMLScriptElement> {
        self.runner.or_init(|| {
            let creator = match self.line {
                Some(line) => ElementCreator::ParserCreated(line),
                None => ElementCreator::ScriptCreated,
            };
            let runner = HTMLScriptElement::new(
                cx,
                local_name!("script"),
                None,
                &self.owner_document(),
                None,
                creator,
            );
            runner.stand_for(self);
            runner
        })
    }

    /// The parser of XML has read all of this, and runs it now.
    pub(crate) fn runner_for_parser(&self, cx: &mut JSContext) -> DomRoot<HTMLScriptElement> {
        self.is_being_read.set(false);
        self.runner(cx)
    }

    /// The parser of HTML has read all of this, and has gone on since.
    pub(crate) fn run_after_parsing(&self, cx: &mut JSContext) {
        self.is_being_read.set(false);
        self.runner(cx).run_beside_parser(cx);
    }

    /// This came from `innerHTML` or the like, so it never runs.
    pub(crate) fn forget(&self, cx: &mut JSContext) {
        self.is_being_read.set(false);
        self.runner(cx).set_already_started(true);
    }

    /// The opposite, for `createContextualFragment()`.
    pub(crate) fn may_run_again(&self, cx: &mut JSContext) {
        let runner = self.runner(cx);
        runner.set_already_started(false);
        runner.set_parser_inserted(false);
    }

    fn run_if_added(&self, cx: &mut JSContext) {
        if self.upcast::<Node>().is_connected() && !self.is_being_read.get() {
            self.runner(cx)
                .prepare(cx, Some(IntroductionType::INJECTED_SCRIPT));
        }
    }
}

impl VirtualMethods for SVGScriptElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);
        if *attr.local_name() == local_name!("href") &&
            matches!(mutation, AttributeMutation::Set(_))
        {
            self.run_if_added(cx);
        }
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        self.super_type().unwrap().children_changed(cx, mutation);
        if self.upcast::<Node>().is_connected() && !self.is_being_read.get() {
            let script = DomRoot::from_ref(self);
            // As for scripts of HTML: the tree has to be complete first.
            self.owner_document().add_delayed_task(
                task!(SVGScriptPrepare: |cx, script: DomRoot<SVGScriptElement>| {
                    script.run_if_added(cx);
                }),
            );
        }
    }

    fn post_connection_steps(&self, cx: &mut JSContext) {
        self.super_type().unwrap().post_connection_steps(cx);
        self.run_if_added(cx);
    }

    fn cloning_steps(
        &self,
        cx: &mut JSContext,
        copy: &Node,
        maybe_doc: Option<&Document>,
        clone_children: CloneChildrenFlag,
    ) {
        self.super_type()
            .unwrap()
            .cloning_steps(cx, copy, maybe_doc, clone_children);
        if self
            .runner
            .get()
            .is_some_and(|runner| runner.already_started()) &&
            let Some(copy) = copy.downcast::<SVGScriptElement>()
        {
            copy.forget(cx);
        }
    }
}

impl SVGScriptElementMethods<crate::DomTypeHolder> for SVGScriptElement {
    // <https://svgwg.org/svg2-draft/interact.html#ScriptElementTypeAttribute>
    make_getter!(Type, "type");
    make_setter!(SetType, "type");

    /// <https://svgwg.org/svg2-draft/interact.html#ScriptElementCrossoriginAttribute>
    fn GetCrossOrigin(&self) -> Option<DOMString> {
        reflect_cross_origin_attribute(self.upcast::<Element>())
    }

    /// <https://svgwg.org/svg2-draft/interact.html#ScriptElementCrossoriginAttribute>
    fn SetCrossOrigin(&self, cx: &mut JSContext, value: Option<DOMString>) {
        set_cross_origin_attribute(cx, self.upcast::<Element>(), value);
    }

    /// <https://svgwg.org/svg2-draft/interact.html#__svg__SVGScriptElement__referrerPolicy>
    fn ReferrerPolicy(&self) -> DOMString {
        reflect_referrer_policy_attribute(self.upcast::<Element>())
    }

    // <https://svgwg.org/svg2-draft/interact.html#__svg__SVGScriptElement__referrerPolicy>
    make_setter!(SetReferrerPolicy, "referrerpolicy");

    /// <https://svgwg.org/svg2-draft/linking.html#__svg__SVGURIReference__href>
    fn Href(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.href
            .or_init(|| SVGAnimatedString::new(cx, self.upcast(), local_name!("href")))
    }
}
