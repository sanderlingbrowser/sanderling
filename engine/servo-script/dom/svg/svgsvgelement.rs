/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use kurbo::Affine;
use layout_api::SVGElementData;
use net_traits::image_cache::{InlineSvgSource, SvgFit};
use rustc_hash::FxHasher;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;

use crate::dom::bindings::codegen::Bindings::SVGSVGElementBinding::SVGSVGElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::console::Console;
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::geometry::dommatrix::DOMMatrix;
use crate::dom::geometry::dompoint::DOMPoint;
use crate::dom::geometry::domrect::DOMRect;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{
    ChildrenMutation, Node, NodeDamage, NodeTraits, UnbindContext,
};
use crate::dom::svg::inline_svg;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svggraphicselement::{SVGGraphicsElement, new_matrix};

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    #[no_trace]
    uuid: Uuid,
    viewbox_ratio: Cell<Option<f32>>,
    /// Whether the image cache knows what this looks like. If not, layout asks for it.
    is_serialized: Cell<bool>,
    /// A hash of what the image cache was told last.
    serialized_hash: Cell<Option<u64>>,
}

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        SVGSVGElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            uuid: Uuid::new_v4(),
            viewbox_ratio: Default::default(),
            is_serialized: Default::default(),
            serialized_hash: Default::default(),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSVGElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGSVGElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    /// Sanderling: writes this down as it looks now, for the image cache, which draws it. Returns
    /// nothing if it is the same as before. See `inline_svg.rs`.
    pub(crate) fn serialize_if_changed(&self, cx: &mut JSContext) -> Option<InlineSvgSource> {
        let xml = inline_svg::serialize(cx, self.upcast());
        let fit = self.fit();
        let mut hasher = FxHasher::default();
        xml.hash(&mut hasher);
        format!("{fit:?}").hash(&mut hasher);
        let hash = Some(hasher.finish());
        self.is_serialized.set(true);
        (self.serialized_hash.replace(hash) != hash).then_some(InlineSvgSource {
            id: self.uuid,
            xml,
            fit,
        })
    }

    /// <https://svgwg.org/svg2-draft/coords.html#PreserveAspectRatioAttribute>
    fn fit(&self) -> SvgFit {
        if self.view_box_size().is_none() {
            return SvgFit::NoViewBox;
        }
        let middle = SvgFit::Keep {
            x: 0.5,
            y: 0.5,
            covers: false,
        };
        let Some(value) = self
            .upcast::<Element>()
            .get_attribute_string_value(&LocalName::from("preserveAspectRatio"))
        else {
            return middle;
        };
        let mut words = value.split_ascii_whitespace();
        let Some(align) = words.next() else {
            return middle;
        };
        if align == "none" {
            return SvgFit::Stretch;
        }
        let part = |min: &str, mid: &str, max: &str| {
            [(min, 0.), (mid, 0.5), (max, 1.)]
                .into_iter()
                .find_map(|(name, at)| align.contains(name).then_some(at))
        };
        match (part("xMin", "xMid", "xMax"), part("YMin", "YMid", "YMax")) {
            (Some(x), Some(y)) => SvgFit::Keep {
                x,
                y,
                covers: words.next() == Some("slice"),
            },
            _ => middle,
        }
    }

    pub(crate) fn write_down_again(&self, no_gc: &NoGC) {
        self.is_serialized.set(false);
        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }

    /// The width and height in the `viewBox` attribute, if they are there and not zero.
    pub(crate) fn view_box_size(&self) -> Option<(f32, f32)> {
        let [_, _, width, height] = self.view_box()?;
        Some((width, height))
    }

    fn view_box(&self) -> Option<[f32; 4]> {
        let view_box = self
            .upcast::<Element>()
            .get_attribute_string_value_with_namespace(&ns!(), &local_name!("viewBox"))?;
        let numbers: Vec<f32> = view_box
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty())
            .map(|part| parse_double(part).map(|number| number as f32))
            .collect::<Result<_, _>>()
            .ok()?;
        let view_box: [f32; 4] = numbers.try_into().ok()?;
        (view_box[2] > 0. && view_box[3] > 0.).then_some(view_box)
    }

    /// From the units inside this element to pixels from the corner of its box, which has the
    /// given size.
    pub(crate) fn view_box_transform(&self, width: f64, height: f64) -> Affine {
        let Some(view_box) = self.view_box() else {
            return Affine::IDENTITY;
        };
        let [x, y, box_width, box_height] = view_box.map(f64::from);
        let (scale_x, scale_y) = (width / box_width, height / box_height);
        let start = Affine::translate((-x, -y));
        match self.fit() {
            SvgFit::NoViewBox => Affine::IDENTITY,
            SvgFit::Stretch => Affine::scale_non_uniform(scale_x, scale_y) * start,
            SvgFit::Keep { x, y, covers } => {
                let scale = if covers {
                    scale_x.max(scale_y)
                } else {
                    scale_x.min(scale_y)
                };
                let rest = (
                    (width - box_width * scale) * x as f64,
                    (height - box_height * scale) * y as f64,
                );
                Affine::translate(rest) * Affine::scale(scale) * start
            },
        }
    }

    /// The size in pixels that a document with this root has by itself, for another page that
    /// shows it.
    pub(crate) fn natural_size(&self) -> Option<(f32, f32)> {
        let length = |name: LocalName| {
            let value = self.upcast::<Element>().get_attribute_string_value(&name)?;
            let number = value.trim().trim_end_matches("px").parse::<f32>().ok()?;
            (number.is_finite() && number > 0.).then_some(number)
        };
        let (width, height) = (length(local_name!("width")), length(local_name!("height")));
        if let (Some(width), Some(height)) = (width, height) {
            return Some((width, height));
        }
        let (box_width, box_height) = self.view_box_size()?;
        let ratio = box_width / box_height;
        let width = width
            .or_else(|| height.map(|height| height * ratio))
            .unwrap_or(300.);
        Some((width, width / ratio))
    }

    /// <https://www.w3.org/TR/SVG11/coords.html#ViewBoxAttribute>
    pub fn ratio_from_view_box(&self, view_box: Option<&DOMString>) -> Option<f32> {
        let view_box = view_box?;

        let view_box_str = view_box.str();
        let mut iter = view_box_str
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = iter.next().and_then(|string| parse_double(string).ok())?;
        let _min_y = iter.next().and_then(|string| parse_double(string).ok())?;

        let width = iter.next().and_then(|string| parse_double(string).ok())?;
        if width == 0f64 {
            return None;
        }
        let height = iter.next().and_then(|string| parse_double(string).ok())?;
        if height == 0f64 {
            return None;
        }
        if width < 0f64 || height < 0f64 {
            Console::error_to_console(
                &self.global(),
                "ViewBox does not have valid dimension".into(),
            );
            return None;
        }

        if iter.next().is_none() {
            Some(width as f32 / height as f32)
        } else {
            None
        }
    }
}

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        let view_box_ratio = self.unsafe_get().viewbox_ratio.get();
        SVGElementData {
            source: self
                .unsafe_get()
                .is_serialized
                .get()
                .then(|| Err(())),
            width,
            height,
            view_box_ratio,
            svg_id,
        }
    }
}

impl SVGSVGElementMethods<crate::DomTypeHolder> for SVGSVGElement {
    svg_length_attributes! {
        X => x, Horizontal, "0";
        Y => y, Vertical, "0";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGPoint>
    fn CreateSVGPoint(&self, cx: &mut JSContext) -> DomRoot<DOMPoint> {
        DOMPoint::new(cx, &self.global(), 0., 0., 0., 1.)
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGMatrix>
    fn CreateSVGMatrix(&self, cx: &mut JSContext) -> DomRoot<DOMMatrix> {
        new_matrix(cx, &self.global(), Affine::IDENTITY)
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGRect>
    fn CreateSVGRect(&self, cx: &mut JSContext) -> DomRoot<DOMRect> {
        DOMRect::new(cx, &self.global(), 0., 0., 0., 0.)
    }
}

impl VirtualMethods for SVGSVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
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

        self.write_down_again(cx.no_gc());
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") | local_name!("height") => {
                let value = &value.str();
                let parser = &mut Parser::new(value);
                let doc = self.owner_document();
                let url = doc.url().into_url().into();
                let context = ParserContext::new(
                    Origin::Author,
                    &url,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH,
                    doc.quirks_mode(),
                    /* namespaces = */ Default::default(),
                    None,
                    None,
                    /* attr_taint = */ Default::default(),
                );
                let val = LengthPercentage::parse_quirky(
                    &context,
                    parser,
                    style::values::specified::AllowQuirks::Always,
                );
                AttrValue::LengthPercentage(value.to_string(), val.ok())
            },

            local_name!("viewBox") => {
                let viewbox_ratio = self.ratio_from_view_box(Some(&value));
                self.viewbox_ratio.set(viewbox_ratio);
                self.super_type()
                    .unwrap()
                    .parse_plain_attribute(name, value)
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(super_type) = self.super_type() {
            super_type.children_changed(cx, mutation);
        }

        self.write_down_again(cx.no_gc());
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext<'_>) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.owner_window()
            .image_cache()
            .remove_inline_svg(&self.uuid);
        self.serialized_hash.set(None);
        self.write_down_again(cx.no_gc());
    }
}
