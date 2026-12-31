/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::OnceCell;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::ElementBinding::ScrollLogicalPosition;
use script_bindings::codegen::GenericBindings::WindowBinding::ScrollBehavior;
use script_bindings::str::DOMString;
use style::color::AbsoluteColor;
use style::parser::ParserContext;
use style::properties::{PropertyDeclaration, PropertyId, SourcePropertyDeclaration, longhands};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::computed::ToComputedValue;
use style::values::generics::NonNegative;
use style::values::generics::length::GenericLengthPercentageOrAuto;
use style::values::generics::svg::{
    GenericSVGLength, GenericSVGOpacity, GenericSVGPaint, GenericSVGPaintFallback,
    GenericSVGPaintKind,
};
use style::values::specified::{self, NoCalcLength};
use style_traits::ParsingMode;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::HTMLOrSVGOrMathMLElementBinding::FocusOptions;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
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
use crate::dom::node::{Node, NodeDamage, NodeTraits};
use crate::dom::svg::geometry;
use crate::dom::svg::svgcircleelement::SVGCircleElement;
use crate::dom::svg::svgellipseelement::SVGEllipseElement;
use crate::dom::svg::svgimageelement::SVGImageElement;
use crate::dom::svg::svgrectelement::SVGRectElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::window::scrolling_box::{ScrollAxisState, ScrollRequirement};

#[dom_struct]
pub(crate) struct SVGElement {
    element: Element,
    style_decl: MutNullableDom<CSSStyleDeclaration>,
    dataset: MutNullableDom<DOMStringMap>,
}

impl SVGElement {
    fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGElement {
        SVGElement::new_inherited_with_state(ElementState::empty(), tag_name, prefix, document)
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGElement {
        SVGElement {
            element: Element::new_inherited_with_state(state, tag_name, ns!(svg), prefix, document),
            style_decl: Default::default(),
            dataset: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGElement::new_inherited(tag_name, prefix, document)),
            document,
            proto,
        )
    }

    fn as_element(&self) -> &Element {
        self.upcast::<Element>()
    }
}

impl VirtualMethods for SVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.as_element() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);
        let element = self.as_element();
        // Sanderling: layout finds out in which drawing this is, and has it drawn again. Classes
        // and inline styles only matter if they change the computed style.
        let name = &**attr.local_name();
        if !matches!(name, "class" | "style" | "id") &&
            !name.starts_with("data-") &&
            !name.starts_with("aria-") &&
            element
                .upcast::<Node>()
                .GetParentElement()
                .is_some_and(|parent| parent.is_svg_element())
        {
            element
                .upcast::<Node>()
                .dirty(cx.no_gc(), NodeDamage::Other);
        }
        if let (&local_name!("nonce"), mutation) = (attr.local_name(), mutation) {
            match mutation {
                AttributeMutation::Set(_) => {
                    let nonce = &**attr.value();
                    element.update_nonce_internal_slot(nonce.to_owned(), cx.no_gc());
                },
                AttributeMutation::Removed => {
                    element.update_nonce_internal_slot(String::new(), cx.no_gc());
                },
            }
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        matches!(
            attr.local_name(),
            &local_name!("fill") |
                &local_name!("fill-opacity") |
                &local_name!("fill-rule") |
                &local_name!("stroke") |
                &local_name!("stroke-width") |
                &local_name!("stroke-linecap") |
                &local_name!("stroke-linejoin") |
                &local_name!("stroke-dasharray") |
                &local_name!("stroke-dashoffset") |
                &local_name!("stroke-miterlimit") |
                &local_name!("stroke-opacity") |
                &local_name!("display") |
                &local_name!("visibility") |
                &local_name!("opacity") |
                &local_name!("cx") |
                &local_name!("cy") |
                &local_name!("r") |
                &local_name!("rx") |
                &local_name!("ry") |
                &local_name!("x") |
                &local_name!("y") |
                &local_name!("width") |
                &local_name!("height")
        ) || matches!(
            &**attr.local_name(),
            "color" |
                "flood-color" |
                "flood-opacity" |
                "font-family" |
                "font-size" |
                "font-style" |
                "font-weight" |
                "letter-spacing" |
                "lighting-color" |
                "pointer-events" |
                "stop-color" |
                "stop-opacity" |
                "text-anchor"
        ) || self
            .super_type()
            .unwrap()
            .attribute_affects_presentational_hints(attr)
    }
}

impl SVGElementMethods<crate::DomTypeHolder> for SVGElement {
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

    // https://html.spec.whatwg.org/multipage/#globaleventhandlers
    global_event_handlers!();

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGElement__ownerSVGElement>
    fn GetOwnerSVGElement(&self) -> Option<DomRoot<SVGSVGElement>> {
        geometry::owner_svg(self.upcast())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGElement__viewportElement>
    fn GetViewportElement(&self) -> Option<DomRoot<SVGElement>> {
        self.GetOwnerSVGElement().map(DomRoot::upcast)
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
            .update_nonce_internal_slot(String::from(value), cx.no_gc())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-fe-autofocus>
    fn Autofocus(&self) -> bool {
        self.element.has_attribute(&local_name!("autofocus"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-fe-autofocus>
    fn SetAutofocus(&self, cx: &mut JSContext, autofocus: bool) {
        self.element
            .set_bool_attribute(cx, &local_name!("autofocus"), autofocus);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-focus>
    fn Focus(&self, cx: &mut js::context::JSContext, options: &FocusOptions) {
        // 1. If the allow focus steps given this's node document return false, then return.
        // TODO: Implement this.

        // 2. Run the focusing steps for this.
        if !self
            .upcast::<Node>()
            .run_the_focusing_steps(cx, None, FocusTrigger::Script)
        {
            // The specification seems to imply we should scroll into view even if this element
            // is not a focusable area. No browser does this, so we return early in that case.
            // See https://github.com/whatwg/html/issues/12231.
            return;
        }

        // > 3. If options["focusVisible"] is true, or does not exist but in an
        // >    implementation-defined  way the user agent determines it would be best to do so,
        // >    then indicate focus. TODO: Implement this.
        // TODO: Implement this.

        // > 4. If options["preventScroll"] is false, then scroll a target into view given this,
        // >    "auto", "center", and "center".
        if !options.preventScroll {
            let scroll_axis = ScrollAxisState {
                position: ScrollLogicalPosition::Center,
                requirement: ScrollRequirement::IfNotVisible,
            };
            self.upcast::<Element>().scroll_into_view_with_options(
                cx,
                ScrollBehavior::Smooth,
                scroll_axis,
                scroll_axis,
                None,
                None,
            );
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-blur>
    fn Blur(&self, cx: &mut js::context::JSContext) {
        // TODO: Run the unfocusing steps. Focus the top-level document, not
        //       the current document.
        if !self.as_element().focus_state() {
            return;
        }
        // <https://html.spec.whatwg.org/multipage/#unfocusing-steps>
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

impl<'dom> LayoutDom<'dom, SVGElement> {
    #[expect(unsafe_code)]
    pub(crate) fn synthesize_presentational_hints(
        self,
        document: LayoutDom<'dom, Document>,
        push: &mut impl FnMut(PropertyDeclaration),
    ) {
        let element = self.upcast::<Element>();
        // Sanderling: iterate `element.attrs()` once instead of scanning the attribute list
        // 27-33x with dynamic `LocalName::from(...)`, construct `UrlExtraData`/`ParserContext`
        // lazily, use zero-cssparser inline fast paths for common lengths/numbers/colors, and
        // skip `<path d="...">` (neither `inline_svg.rs` nor `geometry.rs` reads `style.get_svg().d`).
        let attrs = unsafe { element.unsafe_get().attrs().borrow_for_layout() };
        if attrs.len() == 0 {
            return;
        }

        let url_data = OnceCell::new();
        let mut parser_context: Option<ParserContext<'_>> = None;
        macro_rules! ctx {
            () => {
                parser_context.get_or_insert_with(|| init_svg_parser_context(&url_data, document))
            };
        }

        for entry in attrs.iter() {
            if entry.namespace_for_layout() != &ns!() {
                continue;
            }
            let local_name = entry.local_name_for_layout();
            let attr_value = entry.value_for_layout();
            let value: &str = attr_value;

            match local_name {
                &local_name!("fill") => {
                    if let Some(paint) = parse_fast_paint(value) {
                        push(PropertyDeclaration::Fill(Box::new(paint)));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "fill",
                            value,
                            longhands::fill::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("fill-opacity") => {
                    if let Some(val) = parse_fast_number(value) {
                        push(PropertyDeclaration::FillOpacity(GenericSVGOpacity::Opacity(
                            specified::Opacity::from_computed_value(&val),
                        )));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "fill-opacity",
                            value,
                            longhands::fill_opacity::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("fill-rule") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "fill-rule",
                        value,
                        longhands::fill_rule::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke") => {
                    if let Some(paint) = parse_fast_paint(value) {
                        push(PropertyDeclaration::Stroke(Box::new(paint)));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "stroke",
                            value,
                            longhands::stroke::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("stroke-width") => {
                    if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                        push(PropertyDeclaration::StrokeWidth(
                            GenericSVGLength::LengthPercentage(NonNegative(
                                specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                            )),
                        ));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "stroke-width",
                            value,
                            longhands::stroke_width::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("stroke-linecap") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "stroke-linecap",
                        value,
                        longhands::stroke_linecap::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke-linejoin") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "stroke-linejoin",
                        value,
                        longhands::stroke_linejoin::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke-dasharray") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "stroke-dasharray",
                        value,
                        longhands::stroke_dasharray::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke-dashoffset") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "stroke-dashoffset",
                        value,
                        longhands::stroke_dashoffset::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke-miterlimit") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "stroke-miterlimit",
                        value,
                        longhands::stroke_miterlimit::parse_declared,
                        push,
                    );
                },
                &local_name!("stroke-opacity") => {
                    if let Some(val) = parse_fast_number(value) {
                        push(PropertyDeclaration::StrokeOpacity(
                            GenericSVGOpacity::Opacity(specified::Opacity::from_computed_value(
                                &val,
                            )),
                        ));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "stroke-opacity",
                            value,
                            longhands::stroke_opacity::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("display") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "display",
                        value,
                        longhands::display::parse_declared,
                        push,
                    );
                },
                &local_name!("visibility") => {
                    parse_svg_attr_value(
                        ctx!(),
                        "visibility",
                        value,
                        longhands::visibility::parse_declared,
                        push,
                    );
                },
                &local_name!("opacity") => {
                    if let Some(val) = parse_fast_number(value) {
                        push(PropertyDeclaration::Opacity(
                            specified::Opacity::from_computed_value(&val),
                        ));
                    } else {
                        parse_svg_attr_value(
                            ctx!(),
                            "opacity",
                            value,
                            longhands::opacity::parse_declared,
                            push,
                        );
                    }
                },
                &local_name!("cx") => {
                    if element.is::<SVGCircleElement>() || element.is::<SVGEllipseElement>() {
                        if let Some(px) = parse_fast_px(value) {
                            push(PropertyDeclaration::Cx(specified::LengthPercentage::Length(
                                NoCalcLength::from_px(px),
                            )));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "cx",
                                value,
                                longhands::cx::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("cy") => {
                    if element.is::<SVGCircleElement>() || element.is::<SVGEllipseElement>() {
                        if let Some(px) = parse_fast_px(value) {
                            push(PropertyDeclaration::Cy(specified::LengthPercentage::Length(
                                NoCalcLength::from_px(px),
                            )));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "cy",
                                value,
                                longhands::cy::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("r") => {
                    if element.is::<SVGCircleElement>() {
                        if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                            push(PropertyDeclaration::R(NonNegative(
                                specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                            )));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "r",
                                value,
                                longhands::r::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("rx") => {
                    if element.is::<SVGEllipseElement>() || element.is::<SVGRectElement>() {
                        if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                            push(PropertyDeclaration::Rx(
                                GenericLengthPercentageOrAuto::LengthPercentage(NonNegative(
                                    specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                                )),
                            ));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "rx",
                                value,
                                longhands::rx::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("ry") => {
                    if element.is::<SVGEllipseElement>() || element.is::<SVGRectElement>() {
                        if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                            push(PropertyDeclaration::Ry(
                                GenericLengthPercentageOrAuto::LengthPercentage(NonNegative(
                                    specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                                )),
                            ));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "ry",
                                value,
                                longhands::ry::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("x") => {
                    if element.is::<SVGRectElement>() ||
                        element.is::<SVGImageElement>() ||
                        &**element.local_name() == "foreignObject"
                    {
                        if let Some(px) = parse_fast_px(value) {
                            push(PropertyDeclaration::X(specified::LengthPercentage::Length(
                                NoCalcLength::from_px(px),
                            )));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "x",
                                value,
                                longhands::x::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("y") => {
                    if element.is::<SVGRectElement>() ||
                        element.is::<SVGImageElement>() ||
                        &**element.local_name() == "foreignObject"
                    {
                        if let Some(px) = parse_fast_px(value) {
                            push(PropertyDeclaration::Y(specified::LengthPercentage::Length(
                                NoCalcLength::from_px(px),
                            )));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "y",
                                value,
                                longhands::y::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("width") => {
                    if element.is::<SVGSVGElement>() {
                        if let Some(width) = attr_value.as_length_percentage() {
                            push(PropertyDeclaration::Width(
                                specified::Size::LengthPercentage(NonNegative(width.clone())),
                            ));
                        }
                    } else if element.is::<SVGRectElement>() ||
                        element.is::<SVGImageElement>() ||
                        &**element.local_name() == "foreignObject"
                    {
                        if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                            push(PropertyDeclaration::Width(
                                specified::Size::LengthPercentage(NonNegative(
                                    specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                                )),
                            ));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "width",
                                value,
                                longhands::width::parse_declared,
                                push,
                            );
                        }
                    }
                },
                &local_name!("height") => {
                    if element.is::<SVGSVGElement>() {
                        if let Some(height) = attr_value.as_length_percentage() {
                            push(PropertyDeclaration::Height(
                                specified::Size::LengthPercentage(NonNegative(height.clone())),
                            ));
                        }
                    } else if element.is::<SVGRectElement>() ||
                        element.is::<SVGImageElement>() ||
                        &**element.local_name() == "foreignObject"
                    {
                        if let Some(px) = parse_fast_px(value) && px >= 0.0 {
                            push(PropertyDeclaration::Height(
                                specified::Size::LengthPercentage(NonNegative(
                                    specified::LengthPercentage::Length(NoCalcLength::from_px(px)),
                                )),
                            ));
                        } else {
                            parse_svg_attr_value(
                                ctx!(),
                                "height",
                                value,
                                longhands::height::parse_declared,
                                push,
                            );
                        }
                    }
                },
                // Sanderling: these were only read when the drawing was made, so that scripts and
                // elements further inside did not know of them, and variables in them did nothing.
                _ => match &**local_name {
                    "color" => parse_svg_attr_value(
                        ctx!(),
                        "color",
                        value,
                        longhands::color::parse_declared,
                        push,
                    ),
                    "flood-color" => parse_svg_attr_value(
                        ctx!(),
                        "flood-color",
                        value,
                        longhands::flood_color::parse_declared,
                        push,
                    ),
                    "flood-opacity" => parse_svg_attr_value(
                        ctx!(),
                        "flood-opacity",
                        value,
                        longhands::flood_opacity::parse_declared,
                        push,
                    ),
                    "font-family" => parse_svg_attr_value(
                        ctx!(),
                        "font-family",
                        value,
                        longhands::font_family::parse_declared,
                        push,
                    ),
                    "font-size" => parse_svg_attr_value(
                        ctx!(),
                        "font-size",
                        value,
                        longhands::font_size::parse_declared,
                        push,
                    ),
                    "font-style" => parse_svg_attr_value(
                        ctx!(),
                        "font-style",
                        value,
                        longhands::font_style::parse_declared,
                        push,
                    ),
                    "font-weight" => parse_svg_attr_value(
                        ctx!(),
                        "font-weight",
                        value,
                        longhands::font_weight::parse_declared,
                        push,
                    ),
                    "letter-spacing" => parse_svg_attr_value(
                        ctx!(),
                        "letter-spacing",
                        value,
                        longhands::letter_spacing::parse_declared,
                        push,
                    ),
                    "lighting-color" => parse_svg_attr_value(
                        ctx!(),
                        "lighting-color",
                        value,
                        longhands::lighting_color::parse_declared,
                        push,
                    ),
                    "pointer-events" => parse_svg_attr_value(
                        ctx!(),
                        "pointer-events",
                        value,
                        longhands::pointer_events::parse_declared,
                        push,
                    ),
                    "stop-color" => parse_svg_attr_value(
                        ctx!(),
                        "stop-color",
                        value,
                        longhands::stop_color::parse_declared,
                        push,
                    ),
                    "stop-opacity" => parse_svg_attr_value(
                        ctx!(),
                        "stop-opacity",
                        value,
                        longhands::stop_opacity::parse_declared,
                        push,
                    ),
                    "text-anchor" => parse_svg_attr_value(
                        ctx!(),
                        "text-anchor",
                        value,
                        longhands::text_anchor::parse_declared,
                        push,
                    ),
                    _ => {},
                },
            }
        }
    }
}

#[cold]
fn init_svg_parser_context<'a>(
    url_data: &'a OnceCell<UrlExtraData>,
    document: LayoutDom<'_, Document>,
) -> ParserContext<'a> {
    let url_data = url_data.get_or_init(|| UrlExtraData(document.url_for_layout().get_arc()));
    ParserContext::new(
        Origin::Author,
        url_data,
        Some(CssRuleType::Style),
        ParsingMode::ALLOW_UNITLESS_LENGTH | ParsingMode::ALLOW_ALL_NUMERIC_VALUES,
        document.quirks_mode(),
        Default::default(),
        None,
        None,
        Default::default(),
    )
}

fn parse_svg_attr_value<F>(
    parser_context: &mut ParserContext,
    attr_name: &str,
    value: &str,
    parse: F,
    push: &mut impl FnMut(PropertyDeclaration),
) where
    F: for<'i> FnOnce(
        &ParserContext,
        &mut cssparser::Parser<'i>,
    ) -> Result<PropertyDeclaration, style_traits::ParseError>,
{
    let mut parser = cssparser::Parser::new(value);
    if let Ok(property) = parser.parse_entirely(|parse_input| parse(parser_context, parse_input)) {
        push(property);
    } else if value.contains("var(") &&
        let Ok(id) = PropertyId::parse_enabled_for_all_content(attr_name)
    {
        // Sanderling: a value with variables can only be computed later.
        let mut parser = cssparser::Parser::new(value);
        let mut declarations = SourcePropertyDeclaration::default();
        if PropertyDeclaration::parse_into(&mut declarations, id, parser_context, &mut parser)
            .is_ok()
        {
            declarations.declarations.drain(..).for_each(push);
        }
    }
}

/// Sanderling: fast zero-cssparser parser for plain CSS `<number>` attribute values.
#[inline]
fn parse_fast_number(s: &str) -> Option<f32> {
    let s = s.trim_ascii();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    // CSS `<number>` requires a digit immediately after `.` (unlike Rust's `f32::from_str`,
    // which accepts trailing `.` like `"10."` or `"1.e2"`).
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' && !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            return None;
        }
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Sanderling: fast zero-cssparser parser for unitless or `px` SVG length attributes.
#[inline]
fn parse_fast_px(s: &str) -> Option<f32> {
    let s = s.trim_ascii();
    let bytes = s.as_bytes();
    let num_str = if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
        let prefix = &s[..bytes.len() - 2];
        if prefix.as_bytes().last().is_some_and(u8::is_ascii_whitespace) {
            return None;
        }
        prefix
    } else {
        s
    };
    parse_fast_number(num_str)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Sanderling: fast zero-cssparser parser for common SVG `fill`/`stroke` paint attributes
/// (`none`, `currentColor`, `black`, `white`, `transparent`, `#rgb`, `#rrggbb`, `#rgba`, `#rrggbbaa`).
fn parse_fast_paint(s: &str) -> Option<specified::SVGPaint> {
    let s = s.trim_ascii();
    let kind = if let Some(hex) = s.strip_prefix('#') {
        let b = hex.as_bytes();
        let color = match b.len() {
            3 => {
                let r = hex_nibble(b[0])? * 17;
                let g = hex_nibble(b[1])? * 17;
                let bl = hex_nibble(b[2])? * 17;
                AbsoluteColor::srgb_legacy(r, g, bl, 1.0)
            },
            6 => {
                let r = (hex_nibble(b[0])? << 4) | hex_nibble(b[1])?;
                let g = (hex_nibble(b[2])? << 4) | hex_nibble(b[3])?;
                let bl = (hex_nibble(b[4])? << 4) | hex_nibble(b[5])?;
                AbsoluteColor::srgb_legacy(r, g, bl, 1.0)
            },
            4 => {
                let r = hex_nibble(b[0])? * 17;
                let g = hex_nibble(b[1])? * 17;
                let bl = hex_nibble(b[2])? * 17;
                let a = (hex_nibble(b[3])? * 17) as f32 / 255.0;
                AbsoluteColor::srgb_legacy(r, g, bl, a)
            },
            8 => {
                let r = (hex_nibble(b[0])? << 4) | hex_nibble(b[1])?;
                let g = (hex_nibble(b[2])? << 4) | hex_nibble(b[3])?;
                let bl = (hex_nibble(b[4])? << 4) | hex_nibble(b[5])?;
                let a = ((hex_nibble(b[6])? << 4) | hex_nibble(b[7])?) as f32 / 255.0;
                AbsoluteColor::srgb_legacy(r, g, bl, a)
            },
            _ => return None,
        };
        GenericSVGPaintKind::Color(specified::Color::from_absolute_color(color))
    } else if s.eq_ignore_ascii_case("none") {
        GenericSVGPaintKind::None
    } else if s.eq_ignore_ascii_case("currentcolor") {
        GenericSVGPaintKind::Color(specified::Color::CurrentColor)
    } else if s.eq_ignore_ascii_case("black") {
        GenericSVGPaintKind::Color(specified::Color::from_absolute_color(AbsoluteColor::BLACK))
    } else if s.eq_ignore_ascii_case("white") {
        GenericSVGPaintKind::Color(specified::Color::from_absolute_color(AbsoluteColor::WHITE))
    } else if s.eq_ignore_ascii_case("transparent") {
        GenericSVGPaintKind::Color(specified::Color::from_absolute_color(
            AbsoluteColor::TRANSPARENT_BLACK,
        ))
    } else {
        return None;
    };
    Some(GenericSVGPaint {
        kind,
        fallback: GenericSVGPaintFallback::Unset,
    })
}
