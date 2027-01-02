/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::ElementBinding::ScrollLogicalPosition;
use script_bindings::codegen::GenericBindings::WindowBinding::ScrollBehavior;
use script_bindings::str::DOMString;
use style::parser::ParserContext;
use style::properties::{PropertyDeclaration, longhands};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::specified::FontSize;
use style_traits::{ParseError, ParsingMode, StyleParseErrorKind};
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::HTMLOrSVGOrMathMLElementBinding::FocusOptions;
use crate::dom::bindings::codegen::Bindings::MathMLElementBinding::MathMLElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, LayoutDom, MutNullableDom};
use crate::dom::css::cssstyledeclaration::{
    CSSModificationAccess, CSSStyleDeclaration, CSSStyleOwner,
};
use crate::dom::document::Document;
use crate::dom::document::focus::FocusableArea;
use crate::dom::domstringmap::DOMStringMap;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::node::focus::FocusTrigger;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, Node, NodeDamage, NodeTraits};
use crate::dom::stylepropertymap::StylePropertyMap;
use crate::dom::window::scrolling_box::{ScrollAxisState, ScrollRequirement};

#[dom_struct]
pub(crate) struct MathMLElement {
    element: Element,
    style_decl: MutNullableDom<CSSStyleDeclaration>,
    dataset: MutNullableDom<DOMStringMap>,
}

/// <https://w3c.github.io/mathml-core/#dom-mathmlelement>
impl MathMLElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> MathMLElement {
        MathMLElement {
            element: Element::new_inherited_with_state(
                ElementState::empty(),
                tag_name,
                ns!(mathml),
                prefix,
                document,
            ),
            style_decl: Default::default(),
            dataset: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<MathMLElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(MathMLElement::new_inherited(tag_name, prefix, document)),
            document,
            proto,
        )
    }

    fn as_element(&self) -> &Element {
        self.upcast::<Element>()
    }
}

impl VirtualMethods for MathMLElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.as_element() as &dyn VirtualMethods)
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

        let element = self.as_element();
        if let (&local_name!("nonce"), mutation) = (attr.local_name(), mutation) {
            match mutation {
                AttributeMutation::Set(..) => {
                    let nonce = &**attr.value();
                    element.update_nonce_internal_slot(nonce.to_owned(), cx.no_gc());
                },
                AttributeMutation::Removed => {
                    element.update_nonce_internal_slot(String::new(), cx.no_gc());
                },
            }
        }
        // Sanderling: layout reads these when it makes the boxes.
        if matches!(
            &**attr.local_name(),
            "accent" |
                "accentunder" |
                "columnspan" |
                "depth" |
                "form" |
                "height" |
                "largeop" |
                "linethickness" |
                "lspace" |
                "maxsize" |
                "minsize" |
                "movablelimits" |
                "rowspan" |
                "rspace" |
                "stretchy" |
                "symmetric" |
                "voffset" |
                "width"
        ) {
            self.upcast::<Node>()
                .dirty(cx.no_gc(), NodeDamage::Other);
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        self.super_type().unwrap().bind_to_tree(cx, context);
        let element = self.as_element();
        if context.tree_connected && element.has_attribute(&local_name!("autofocus")) {
            self.owner_document()
                .focus_handler()
                .add_autofocus_candidate(element);
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("mathcolor") |
            &local_name!("mathbackground") |
            &local_name!("mathsize") |
            &local_name!("mathvariant") |
            &local_name!("displaystyle") |
            &local_name!("scriptlevel") |
            &local_name!("dir") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }
}

impl<'dom> LayoutDom<'dom, MathMLElement> {
    /// Synthesizes presentational hints for MathML attributes that map directly to CSS properties.
    /// <https://w3c.github.io/mathml-core/#css-styling>
    /// <https://w3c.github.io/mathml-core/#global-attributes>
    pub(crate) fn synthesize_presentational_hints(
        self,
        document: LayoutDom<'dom, Document>,
        push: &mut impl FnMut(PropertyDeclaration),
    ) {
        // Sanderling: most elements of formulas have no attributes at all.
        let element = self.upcast::<Element>();
        if !element.has_attributes_for_layout() {
            return;
        }
        let url_data = UrlExtraData(document.url_for_layout().get_arc());
        let parser_context = ParserContext::new(
            Origin::Author,
            &url_data,
            Some(CssRuleType::Style),
            ParsingMode::DEFAULT,
            document.quirks_mode(),
            Default::default(),
            None,
            None,
            Default::default(),
        );
        let attribute = |name| element.get_attr_val_for_layout(&ns!(), &name);
        let mut parse = |value: Option<&str>, parse: ParseDeclaration| {
            let Some(value) = value else {
                return;
            };
            let mut parser = cssparser::Parser::new(value);
            if let Ok(property) = parser.parse_entirely(|input| parse(&parser_context, input)) {
                push(property);
            }
        };

        // https://w3c.github.io/mathml-core/#dfn-mathcolor
        // https://w3c.github.io/mathml-core/#dfn-mathbackground
        parse(
            attribute(local_name!("mathcolor")),
            longhands::color::parse_declared,
        );
        parse(
            attribute(local_name!("mathbackground")),
            longhands::background_color::parse_declared,
        );
        // https://w3c.github.io/mathml-core/#dfn-mathsize
        // Keywords such as `big` and `larger` are not allowed.
        parse(
            attribute(local_name!("mathsize")),
            |context, input| match longhands::font_size::parse_declared(context, input)? {
                size @ PropertyDeclaration::FontSize(FontSize::Length(..)) => Ok(size),
                _ => Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
            },
        );
        // https://w3c.github.io/mathml-core/#dfn-dir
        parse(
            attribute(local_name!("dir")).filter(|dir| is_one_of(dir, ["ltr", "rtl"])),
            longhands::direction::parse_declared,
        );
        // https://w3c.github.io/mathml-core/#dfn-displaystyle
        parse(
            match attribute(local_name!("displaystyle")) {
                Some(value) if value.eq_ignore_ascii_case("true") => Some("normal"),
                Some(value) if value.eq_ignore_ascii_case("false") => Some("compact"),
                _ => None,
            },
            longhands::math_style::parse_declared,
        );
        // https://w3c.github.io/mathml-core/#dfn-scriptlevel
        let script_level = attribute(local_name!("scriptlevel")).and_then(script_level);
        parse(
            script_level.as_deref(),
            longhands::math_depth::parse_declared,
        );
        // https://w3c.github.io/mathml-core/#dfn-mathvariant
        if *element.local_name() == local_name!("mi") {
            parse(
                attribute(local_name!("mathvariant"))
                    .filter(|variant| is_one_of(variant, ["normal"]))
                    .map(|_| "none"),
                longhands::text_transform::parse_declared,
            );
        }
    }
}

type ParseDeclaration =
    fn(&ParserContext, &mut cssparser::Parser<'_>) -> Result<PropertyDeclaration, ParseError>;

fn is_one_of<const COUNT: usize>(value: &str, keywords: [&str; COUNT]) -> bool {
    keywords
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
}

/// The `math-depth` for a `scriptlevel`: with a sign, it is added to the one of the parent.
fn script_level(value: &str) -> Option<String> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(if digits.len() == value.len() {
        value.to_owned()
    } else {
        format!("add({value})")
    })
}

impl MathMLElementMethods<crate::DomTypeHolder> for MathMLElement {
    global_event_handlers!();

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-elementcssinlinestyle-attributestylemap>
    fn AttributeStyleMap(&self, cx: &mut JSContext) -> DomRoot<StylePropertyMap> {
        let declaration = self.Style(cx);
        self.upcast::<Element>()
            .attribute_style_map(cx, &declaration)
    }

    /// <https://html.spec.whatwg.org/multipage/#the-style-attribute>
    fn Style(&self, cx: &mut JSContext) -> DomRoot<CSSStyleDeclaration> {
        self.style_decl.or_init(|| {
            let global = self.owner_window();
            CSSStyleDeclaration::new(
                cx,
                &global,
                CSSStyleOwner::Element(Dom::from_ref(self.upcast())),
                None,
                CSSModificationAccess::ReadWrite,
            )
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-dataset>
    fn Dataset(&self, cx: &mut JSContext) -> DomRoot<DOMStringMap> {
        self.dataset
            .or_init(|| DOMStringMap::new(cx, self.upcast()))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-noncedelement-nonce>
    fn Nonce(&self) -> DOMString {
        self.as_element().nonce_value().into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-noncedelement-nonce>
    fn SetNonce(&self, cx: &mut JSContext, value: DOMString) {
        self.as_element()
            .update_nonce_internal_slot(String::from(value), cx.no_gc());
    }

    // <https://html.spec.whatwg.org/multipage/#dom-fe-autofocus>
    make_bool_getter!(Autofocus, "autofocus");

    // <https://html.spec.whatwg.org/multipage/#dom-fe-autofocus>
    make_bool_setter!(SetAutofocus, "autofocus");

    /// <https://html.spec.whatwg.org/multipage/#dom-focus>
    fn Focus(&self, cx: &mut JSContext, options: &FocusOptions) {
        if !self
            .upcast::<Node>()
            .run_the_focusing_steps(cx, None, FocusTrigger::Script)
        {
            return;
        }

        if let Some(focus_visible) = options.focusVisible {
            self.owner_document()
                .focus_handler()
                .indicate_focus(cx.no_gc(), focus_visible);
        }

        if !options.preventScroll {
            let scroll_axis = ScrollAxisState {
                position: ScrollLogicalPosition::Center,
                requirement: ScrollRequirement::IfNotVisible,
            };
            self.upcast::<Element>().scroll_into_view_with_options(
                cx,
                ScrollBehavior::Auto,
                scroll_axis,
                scroll_axis,
                None,
                None,
            );
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-blur>
    fn Blur(&self, cx: &mut JSContext) {
        if !self.as_element().focus_state() {
            return;
        }
        self.owner_document().focus_handler().focus(
            cx,
            &FocusableArea::Viewport,
            FocusTrigger::Script,
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-tabindex>
    fn TabIndex(&self) -> i32 {
        self.element.tab_index()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-tabindex>
    fn SetTabIndex(&self, cx: &mut JSContext, tab_index: i32) {
        self.element
            .set_attribute(cx, &local_name!("tabindex"), tab_index.into());
    }
}
