/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::ElementBinding::ScrollLogicalPosition;
use script_bindings::codegen::GenericBindings::WindowBinding::ScrollBehavior;
use script_bindings::str::DOMString;
use servo_arc::Arc;
use style::attr::AttrValue;
use style::parser::ParserContext;
use style::properties::{
    Importance, PropertyDeclaration, PropertyDeclarationBlock, PropertyDeclarationId, PropertyId,
    SourcePropertyDeclaration, longhands, parse_one_declaration_into,
};
use style::shared_lock::Locked;
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::generics::NonNegative;
use style::values::specified;
use style_traits::ParsingMode;
use stylo_dom::ElementState;

use crate::dom::stylepropertymap::StylePropertyMap;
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
use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::svg::svgcircleelement::SVGCircleElement;
use crate::dom::svg::svgellipseelement::SVGEllipseElement;
use crate::dom::svg::svgimageelement::SVGImageElement;
use crate::dom::svg::svgpathelement::SVGPathElement;
use crate::dom::svg::svgrectelement::SVGRectElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::window::scrolling_box::{ScrollAxisState, ScrollRequirement};

#[dom_struct]
pub(crate) struct SVGElement {
    element: Element,
    style_decl: MutNullableDom<CSSStyleDeclaration>,
    dataset: MutNullableDom<DOMStringMap>,
    class_name: MutNullableDom<SVGAnimatedString>,
    /// Sanderling: what `<animate>` and its like make of the attributes now.
    #[no_trace]
    #[ignore_malloc_size_of = "Only there while something moves"]
    animated: DomRefCell<Option<Box<Animated>>>,
}

/// Attributes with their values.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SVGValues(pub Vec<(String, String)>);

impl SVGValues {
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(other, _)| other == name)
            .map(|(_, value)| &**value)
    }
}

struct Animated {
    values: SVGValues,
    /// What the attributes would be without the animations.
    bases: Vec<(String, Option<String>)>,
    /// Those of them that are properties.
    declarations: Arc<Locked<PropertyDeclarationBlock>>,
}

/// The attributes that are properties of CSS on every element.
const PROPERTIES: [&str; 45] = [
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "cursor",
    "direction",
    "display",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-weight",
    "letter-spacing",
    "lighting-color",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "opacity",
    "overflow",
    "paint-order",
    "pointer-events",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "vector-effect",
    "visibility",
];

/// The property that an attribute of an element stands for, if it is one.
fn property_of(element: &Element, name: &str) -> Option<PropertyId> {
    let element_name = &**element.local_name();
    let is_property = match name {
        "x" | "y" | "width" | "height" => {
            matches!(element_name, "rect" | "image" | "foreignObject") ||
                element_name == "svg" && matches!(name, "width" | "height")
        },
        "cx" | "cy" => matches!(element_name, "circle" | "ellipse"),
        "r" => element_name == "circle",
        "rx" | "ry" => matches!(element_name, "rect" | "ellipse"),
        name => PROPERTIES.contains(&name),
    };
    is_property
        .then(|| PropertyId::parse_enabled_for_all_content(name).ok())
        .flatten()
}

/// The value of an attribute that the drawing has now, which can come from an animation.
pub(crate) fn drawn_attribute(element: &Element, name: &LocalName) -> Option<String> {
    if let Some(svg_element) = element.downcast::<SVGElement>() &&
        let Some(animated) = &*svg_element.animated.borrow() &&
        let Some(value) = animated.values.get(name)
    {
        return Some(value.to_owned());
    }
    element
        .get_attribute_string_value(name)
        .map(|value| value.to_string())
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
            class_name: Default::default(),
            animated: Default::default(),
        }
    }

    pub(crate) fn animated_values(&self) -> SVGValues {
        match &*self.animated.borrow() {
            Some(animated) => animated.values.clone(),
            None => SVGValues::default(),
        }
    }

    /// The value that an attribute has without animations. For properties, stylesheets count too.
    pub(crate) fn base_value(&self, name: &str) -> Option<String> {
        if let Some(animated) = &*self.animated.borrow() &&
            let Some((_, base)) = animated.bases.iter().find(|(other, _)| other == name)
        {
            return base.clone();
        }
        let element = self.as_element();
        if let Some(property) = property_of(element, name) &&
            let Some(longhand) = property.longhand_id() &&
            let Some(style) = element.style_without_reflow()
        {
            let value =
                style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
            // Numbers without a unit are pixels here.
            return Some(match value.strip_suffix("px") {
                Some(number) if number.parse::<f64>().is_ok() => number.to_owned(),
                _ => value,
            });
        }
        element
            .get_attribute_string_value(&LocalName::from(name))
            .map(|value| value.to_string())
    }

    /// Takes over what the animations make of the attributes. Returns whether that is new.
    pub(crate) fn set_animated_values(&self, no_gc: &NoGC, values: SVGValues) -> bool {
        let element = self.as_element();
        if values == self.animated_values() {
            return false;
        }
        let animated = (!values.0.is_empty()).then(|| {
            let document = element.owner_document();
            let url_data = UrlExtraData(document.url().get_arc());
            let mut block = PropertyDeclarationBlock::new();
            for (name, value) in &values.0 {
                let is_path = name == "d" && element.is::<SVGPathElement>();
                let property = if is_path {
                    PropertyId::parse_enabled_for_all_content(name).ok()
                } else {
                    property_of(element, name)
                };
                let Some(property) = property else {
                    continue;
                };
                // Stylesheets write it in another way than the attribute.
                let value = &*if is_path {
                    Cow::Owned(format!("path(\"{value}\")"))
                } else {
                    Cow::Borrowed(&**value)
                };
                let mut declarations = SourcePropertyDeclaration::default();
                if parse_one_declaration_into(
                    &mut declarations,
                    property,
                    value,
                    Origin::Author,
                    &url_data,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH | ParsingMode::ALLOW_ALL_NUMERIC_VALUES,
                    document.quirks_mode(),
                    CssRuleType::Style,
                )
                .is_ok()
                {
                    block.extend(declarations.drain(), Importance::Normal);
                }
            }
            Box::new(Animated {
                bases: values
                    .0
                    .iter()
                    .map(|(name, _)| (name.clone(), self.base_value(name)))
                    .collect(),
                declarations: Arc::new(document.style_shared_author_lock().wrap(block)),
                values,
            })
        });
        *self.animated.borrow_mut() = animated;
        element.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
        true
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
        if let Some(animated) = &mut *self.animated.borrow_mut() &&
            let Some((_, base)) = animated
                .bases
                .iter_mut()
                .find(|(name, _)| **name == **attr.local_name())
        {
            *base = mutation.new_value(attr).map(|value| value.to_string());
        }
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
                &local_name!("height") |
                &local_name!("d")
        ) || matches!(
            &**attr.local_name(),
            "clip-rule" |
                "color" |
                "transform-origin" |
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
        ) || &**attr.local_name() == "transform" && self.is::<SVGSVGElement>() ||
            self
            .super_type()
            .unwrap()
            .attribute_affects_presentational_hints(attr)
    }
}

impl SVGElementMethods<crate::DomTypeHolder> for SVGElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGElement__className>
    fn ClassName(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.class_name
            .or_init(|| SVGAnimatedString::new(cx, self, local_name!("class")))
    }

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
        // >    then indicate focus.
        //
        // The case where it does not exist is handled when the focus changes.
        if let Some(focus_visible) = options.focusVisible {
            self.owner_document()
                .focus_handler()
                .indicate_focus(cx.no_gc(), focus_visible);
        }

        // > 4. If options["preventScroll"] is false, then scroll a target into view given this,
        // >    "auto", "center", and "center".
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
    /// The properties that animations change now.
    #[expect(unsafe_code)]
    pub(crate) fn animated_declarations(
        self,
    ) -> Option<&'dom Arc<Locked<PropertyDeclarationBlock>>> {
        let animated = unsafe { self.unsafe_get().animated.borrow_for_layout() };
        animated.as_ref().map(|animated| &animated.declarations)
    }

    pub(crate) fn synthesize_presentational_hints(
        self,
        document: LayoutDom<'dom, Document>,
        push: &mut impl FnMut(PropertyDeclaration),
    ) {
        let element = self.upcast::<Element>();

        if element.is::<SVGSVGElement>() {
            if let Some(width) = element
                .get_attr_for_layout(&ns!(), &local_name!("width"))
                .and_then(AttrValue::as_length_percentage)
            {
                push(PropertyDeclaration::Width(
                    specified::Size::LengthPercentage(NonNegative(width.clone())),
                ));
            }
            if let Some(height) = element
                .get_attr_for_layout(&ns!(), &local_name!("height"))
                .and_then(AttrValue::as_length_percentage)
            {
                push(PropertyDeclaration::Height(
                    specified::Size::LengthPercentage(NonNegative(height.clone())),
                ));
            }
        }
        // The layout of the page transforms drawings. For what is inside them, it is enough to read the
        // attribute when they are drawn.
        if element.is::<SVGSVGElement>() &&
            let Some(value) =
                element.get_attr_val_for_layout(&ns!(), &local_name!("transform"))
        {
            push(PropertyDeclaration::Transform(geometry::css_matrix(value)));
        }
        let url_data = UrlExtraData(document.url_for_layout().get_arc());
        let parsing_mode =
            ParsingMode::ALLOW_UNITLESS_LENGTH | ParsingMode::ALLOW_ALL_NUMERIC_VALUES;
        let mut parser_context = ParserContext::new(
            Origin::Author,
            &url_data,
            Some(CssRuleType::Style),
            parsing_mode,
            document.quirks_mode(),
            Default::default(),
            None,
            None,
            Default::default(),
        );

        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("fill"),
            longhands::fill::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("fill-opacity"),
            longhands::fill_opacity::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("clip-rule"),
            longhands::clip_rule::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("fill-rule"),
            longhands::fill_rule::parse_declared,
            push,
        );

        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke"),
            longhands::stroke::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-width"),
            longhands::stroke_width::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-linecap"),
            longhands::stroke_linecap::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-linejoin"),
            longhands::stroke_linejoin::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-dasharray"),
            longhands::stroke_dasharray::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-dashoffset"),
            longhands::stroke_dashoffset::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-miterlimit"),
            longhands::stroke_miterlimit::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("stroke-opacity"),
            longhands::stroke_opacity::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("display"),
            longhands::display::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("visibility"),
            longhands::visibility::parse_declared,
            push,
        );
        self.parse_svg_attribute(
            &mut parser_context,
            local_name!("opacity"),
            longhands::opacity::parse_declared,
            push,
        );

        // Sanderling: these were only read when the drawing was made, so that scripts and elements
        // further inside did not know of them, and variables in them did nothing.
        macro_rules! parse_attributes {
            ($($name:expr => $property:ident,)*) => {
                $(self.parse_svg_attribute(
                    &mut parser_context,
                    $name,
                    longhands::$property::parse_declared,
                    push,
                );)*
            };
        }
        parse_attributes! {
            local_name!("color") => color,
            local_name!("flood-color") => flood_color,
            local_name!("flood-opacity") => flood_opacity,
            local_name!("font-family") => font_family,
            local_name!("font-size") => font_size,
            local_name!("font-style") => font_style,
            local_name!("font-weight") => font_weight,
            local_name!("letter-spacing") => letter_spacing,
            local_name!("lighting-color") => lighting_color,
            local_name!("pointer-events") => pointer_events,
            local_name!("stop-color") => stop_color,
            local_name!("stop-opacity") => stop_opacity,
            local_name!("transform-origin") => transform_origin,
            local_name!("text-anchor") => text_anchor,
        }

        // Parse geometry attributes based on element type
        // <circle>: https://svgwg.org/svg2-draft/shapes.html#CircleElement
        if element.downcast::<SVGCircleElement>().is_some() {
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("cx"),
                longhands::cx::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("cy"),
                longhands::cy::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("r"),
                longhands::r::parse_declared,
                push,
            );
        }
        // <ellipse>: https://svgwg.org/svg2-draft/shapes.html#EllipseElement
        if element.downcast::<SVGEllipseElement>().is_some() {
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("cx"),
                longhands::cx::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("cy"),
                longhands::cy::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("rx"),
                longhands::rx::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("ry"),
                longhands::ry::parse_declared,
                push,
            );
        }
        // <rect>: https://svgwg.org/svg2-draft/shapes.html#RectElement
        if element.downcast::<SVGRectElement>().is_some() {
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("x"),
                longhands::x::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("y"),
                longhands::y::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("width"),
                longhands::width::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("height"),
                longhands::height::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("rx"),
                longhands::rx::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("ry"),
                longhands::ry::parse_declared,
                push,
            );
        }
        // <image>: https://svgwg.org/svg2-draft/embedded.html#ImageElement
        // <foreignObject>: https://svgwg.org/svg2-draft/embedded.html#ForeignObjectElement
        if element.downcast::<SVGImageElement>().is_some() ||
            &**element.local_name() == "foreignObject"
        {
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("x"),
                longhands::x::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("y"),
                longhands::y::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("width"),
                longhands::width::parse_declared,
                push,
            );
            self.parse_svg_attribute(
                &mut parser_context,
                local_name!("height"),
                longhands::height::parse_declared,
                push,
            );
        }
        // <path>: https://svgwg.org/svg2-draft/paths.html#PathElement
        if element.downcast::<SVGPathElement>().is_some() {
            // The d CSS property only accepts `none` or `path(<string>)`,
            // but the SVG presentation attribute uses raw path data (e.g. "M0,0 L1,1").
            // Wrap the raw path data in `path("...")` so the CSS parser can handle it.
            if let Some(value) = element.get_attr_val_for_layout(&ns!(), &local_name!("d")) {
                if value.eq_ignore_ascii_case("none") {
                    let mut parser = cssparser::Parser::new(value);
                    if let Ok(property) =
                        parser.parse_entirely(|i| longhands::d::parse_declared(&parser_context, i))
                    {
                        push(property);
                    }
                } else {
                    let wrapped = format!("path(\"{}\")", value);
                    let mut parser = cssparser::Parser::new(&wrapped);
                    if let Ok(property) = parser.parse_entirely(|parse_input| {
                        longhands::d::parse_declared(&parser_context, parse_input)
                    }) {
                        push(property);
                    }
                }
            }
        }
    }

    fn parse_svg_attribute<F>(
        self,
        parser_context: &mut ParserContext,
        attr_name: LocalName,
        parse: F,
        push: &mut impl FnMut(PropertyDeclaration),
    ) where
        F: for<'i> FnOnce(
            &ParserContext,
            &mut cssparser::Parser<'i>,
        ) -> Result<PropertyDeclaration, style_traits::ParseError>,
    {
        let element = self.upcast::<Element>();
        if let Some(value) = element.get_attr_val_for_layout(&ns!(), &attr_name) {
            let mut parser = cssparser::Parser::new(value);
            if let Ok(property) =
                parser.parse_entirely(|parse_input| parse(parser_context, parse_input))
            {
                push(property);
            } else if value.contains("var(") &&
                let Ok(id) = PropertyId::parse_enabled_for_all_content(&attr_name)
            {
                // Sanderling: a value with variables can only be computed later.
                let mut parser = cssparser::Parser::new(value);
                let mut declarations = SourcePropertyDeclaration::default();
                if PropertyDeclaration::parse_into(
                    &mut declarations,
                    id,
                    parser_context,
                    &mut parser,
                )
                .is_ok()
                {
                    declarations.declarations.drain(..).for_each(push);
                }
            }
        }
    }
}
