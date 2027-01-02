/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use kurbo::Affine;
use layout_api::{BoxAreaType, SVGElementData};
use net_traits::image_cache::{InlineSvgSource, SvgFit};
use rustc_hash::FxHasher;
use style::Atom;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;

use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::SVGSVGElementBinding::SVGSVGElementMethods;
use crate::dom::bindings::codegen::Bindings::SelectionBinding::SelectionMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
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
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{ChildrenMutation, Node, NodeDamage, NodeTraits, UnbindContext};
use crate::dom::svg::geometry::{TransformFunction, owner_svg};
use crate::dom::svg::inline_svg;
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svganimationelement::outermost_svg;
use crate::dom::svg::svgelement::drawn_attribute;
use crate::dom::svg::svggraphicselement::{SVGGraphicsElement, new_matrix};
use crate::dom::svg::svglength::{Length, SVGLength};
use crate::dom::svg::svgnumber::SVGNumber;
use crate::dom::svg::svgtransform::{SVGTransform, matrix_function};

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
    /// Whether it has changed, and the document draws it for the next frame.
    is_undrawn: Cell<bool>,
    /// The size of the box that the drawing was made for, if it depends on that.
    drawn_size: Cell<Option<(f32, f32)>>,
    /// A hash of what the image cache was told last.
    serialized_hash: Cell<Option<u64>>,
    view_box_object: MutNullableDom<SVGAnimatedRect>,
    /// When the clock of the drawing began, in seconds of the document's timeline. Only the clock
    /// of the outermost `<svg>` counts.
    clock_start: Cell<Option<f64>>,
    current_scale: Cell<Option<f32>>,
    current_translate: MutNullableDom<DOMPoint>,
    /// The time at which the clock stands still.
    paused_at: Cell<Option<f64>>,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
}

impl SVGSVGElement {
    /// Seconds since the beginning of the drawing. The clock starts when it is asked first.
    pub(crate) fn drawing_time(&self) -> f64 {
        if let Some(paused_at) = self.paused_at.get() {
            return paused_at;
        }
        let now = self.owner_document().current_animation_timeline_value();
        let start = self.clock_start.get().unwrap_or(now);
        self.clock_start.set(Some(start));
        now - start
    }

    pub(crate) fn has_stopped_clock(&self) -> bool {
        self.paused_at.get().is_some()
    }

    fn outermost(&self) -> DomRoot<SVGSVGElement> {
        outermost_svg(self.upcast()).unwrap_or_else(|| DomRoot::from_ref(self))
    }

    fn wake_animations(&self) {
        self.owner_document()
            .animation_manager()
            .drawings()
            .wake(&self.owner_window());
    }

    /// Sanderling: what the image cache knows this element by. Pages can be full of small icons,
    /// and a random number for each would have to come from the system.
    fn next_id() -> Uuid {
        static FIRST: LazyLock<u128> = LazyLock::new(|| Uuid::new_v4().as_u128());
        static MADE: AtomicU64 = AtomicU64::new(0);
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        Uuid::from_u128(FIRST.wrapping_add(made.into()))
    }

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
            uuid: Self::next_id(),
            viewbox_ratio: Default::default(),
            is_serialized: Default::default(),
            is_undrawn: Default::default(),
            drawn_size: Default::default(),
            serialized_hash: Default::default(),
            view_box_object: Default::default(),
            clock_start: Default::default(),
            current_scale: Default::default(),
            current_translate: Default::default(),
            paused_at: Default::default(),
            preserve_aspect_ratio: Default::default(),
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
        // Sanderling: hash `SvgFit` directly instead of formatting it into a heap `String`.
        match fit {
            SvgFit::NoViewBox => 0u8.hash(&mut hasher),
            SvgFit::Stretch => 1u8.hash(&mut hasher),
            SvgFit::Keep { x, y, covers } => {
                2u8.hash(&mut hasher);
                x.to_bits().hash(&mut hasher);
                y.to_bits().hash(&mut hasher);
                covers.hash(&mut hasher);
            },
        }
        if xml.contains("<text") {
            // The same text looks different once its font has arrived.
            let fonts = self.global().font_context().web_fonts_version();
            fonts.hash(&mut hasher);
        }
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
        let has_view_box = self.view_box_size().is_some();
        // Sanderling: borrow the attribute value without allocating a `String` or dynamic atom.
        self.upcast::<Element>()
            .with_attribute(&ns!(), &local_name!("preserveAspectRatio"), |attr| {
                fit_from_attribute(has_view_box, Some(&**attr.value()))
            })
            .unwrap_or_else(|| fit_from_attribute(has_view_box, None))
    }

    /// Whether the image cache was ever told what this looks like.
    pub(crate) fn was_serialized(&self) -> bool {
        self.serialized_hash.get().is_some()
    }

    /// Whether layout need not know more about this than it does.
    pub(crate) fn can_be_drawn_later(&self) -> bool {
        self.was_serialized() ||
            self.owner_window()
                .image_cache()
                .can_draw_inline_svg_later(&self.uuid)
    }

    pub(crate) fn is_undrawn(&self) -> &Cell<bool> {
        &self.is_undrawn
    }

    /// Whether this can be drawn for the next frame of `document`. If not, layout asks for it when
    /// it comes back.
    pub(crate) fn is_still_in(&self, document: &Document) -> bool {
        let node = self.upcast::<Node>();
        let is_there = node.is_connected() && *node.owner_doc() == *document;
        if !is_there {
            self.is_serialized.set(false);
        }
        is_there
    }

    /// The size of the box in the last layout.
    fn box_size(&self) -> (f32, f32) {
        self.owner_window()
            .box_area_query_without_reflow(self.upcast(), BoxAreaType::Content, true)
            .map(|content| (content.size.width.to_f32_px(), content.size.height.to_f32_px()))
            .unwrap_or_default()
    }

    /// The same for something in the drawing that depends on it. It is made again if that changes.
    pub(crate) fn drawn_box_size(&self) -> (f32, f32) {
        let size = self.box_size();
        if self.drawn_size.replace(Some(size)).is_none() {
            self.owner_document().add_sized_inline_svg(self);
        }
        size
    }

    pub(crate) fn forget_drawn_size(&self) {
        self.drawn_size.set(None);
    }

    pub(crate) fn has_another_size(&self) -> bool {
        self.drawn_size.get() != Some(self.box_size())
    }

    /// The fonts of the page have changed, so text in this can look different.
    pub(crate) fn fonts_changed(&self) {
        self.is_serialized.set(false);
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

    pub(crate) fn view_box(&self) -> Option<[f32; 4]> {
        let view_box = drawn_attribute(self.upcast(), &local_name!("viewBox"))?;
        view_box_from_attribute(&view_box)
    }

    /// From the units inside this element to pixels from the corner of its box, which has the
    /// given size.
    pub(crate) fn view_box_transform(&self, width: f64, height: f64) -> Affine {
        fit_view_box(self.view_box(), self.fit(), width, height)
    }

    /// The size in pixels that a document with this root has by itself, for another page that
    /// shows it.
    pub(crate) fn natural_size(&self) -> Option<(f32, f32)> {
        let length = |name: &LocalName| {
            self.upcast::<Element>()
                .with_attribute(&ns!(), name, |attr| {
                    let number = (&**attr.value())
                        .trim()
                        .trim_end_matches("px")
                        .parse::<f32>()
                        .ok()?;
                    (number.is_finite() && number > 0.).then_some(number)
                })
                .flatten()
        };
        let (width, height) = (
            length(&local_name!("width")),
            length(&local_name!("height")),
        );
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

/// <https://svgwg.org/svg2-draft/coords.html#PreserveAspectRatioAttribute>
pub(crate) fn fit_from_attribute(has_view_box: bool, value: Option<&str>) -> SvgFit {
    if !has_view_box {
        return SvgFit::NoViewBox;
    }
    let middle = SvgFit::Keep {
        x: 0.5,
        y: 0.5,
        covers: false,
    };
    let Some(value) = value else {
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

/// The four numbers in `viewBox`, if they make sense.
pub(crate) fn view_box_from_attribute(view_box: &str) -> Option<[f32; 4]> {
    // Sanderling: parse directly into a stack array instead of collecting into a `Vec`.
    let mut parts = view_box
        .split(|c| char_is_whitespace(c) || c == ',')
        .filter(|part| !part.is_empty());
    let mut values = [0.0f32; 4];
    for slot in &mut values {
        *slot = parse_double(parts.next()?).ok()? as f32;
    }
    if parts.next().is_some() {
        return None;
    }
    (values[2] > 0. && values[3] > 0.).then_some(values)
}

/// From the units of a `viewBox` to those of a box with the given size.
pub(crate) fn fit_view_box(
    view_box: Option<[f32; 4]>,
    fit: SvgFit,
    width: f64,
    height: f64,
) -> Affine {
    let Some(view_box) = view_box else {
        return Affine::IDENTITY;
    };
    let [x, y, box_width, box_height] = view_box.map(f64::from);
    let (scale_x, scale_y) = (width / box_width, height / box_height);
    let start = Affine::translate((-x, -y));
    match fit {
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

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        let view_box_ratio = self.unsafe_get().viewbox_ratio.get();
        SVGElementData {
            source: self.unsafe_get().is_serialized.get().then(|| Err(())),
            width,
            height,
            view_box_ratio,
            svg_id,
        }
    }
}

impl SVGSVGElementMethods<crate::DomTypeHolder> for SVGSVGElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGSVGElement__preserveAspectRatio>
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }

    svg_length_attributes! {
        X => x, Horizontal, "0";
        Y => y, Vertical, "0";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__currentScale>
    // TODO: This and `currentTranslate` do not change the drawing.
    fn CurrentScale(&self) -> Finite<f32> {
        Finite::wrap(self.current_scale.get().unwrap_or(1.))
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__currentScale>
    fn SetCurrentScale(&self, _: &mut JSContext, value: Finite<f32>) {
        if owner_svg(self.upcast()).is_none() {
            self.current_scale.set(Some(*value));
        }
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__currentTranslate>
    fn CurrentTranslate(&self, cx: &mut JSContext) -> DomRoot<DOMPoint> {
        self.current_translate
            .or_init(|| DOMPoint::new(cx, &self.global(), 0., 0., 0., 1.))
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__deselectAll>
    fn DeselectAll(&self, cx: &mut JSContext) {
        if let Some(selection) = self.owner_document().GetSelection(cx) {
            selection.RemoveAllRanges(cx);
        }
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGNumber>
    fn CreateSVGNumber(&self, cx: &mut JSContext) -> DomRoot<SVGNumber> {
        SVGNumber::new(cx, &self.owner_window(), 0.)
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGLength>
    fn CreateSVGLength(&self, cx: &mut JSContext) -> DomRoot<SVGLength> {
        let zero = Length::parse("0").expect("This is a length");
        SVGLength::new_detached(cx, self.upcast(), zero)
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGAngle>
    fn CreateSVGAngle(&self, cx: &mut JSContext) -> DomRoot<SVGAngle> {
        SVGAngle::new(cx, self.upcast(), false, false)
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

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGTransform>
    fn CreateSVGTransform(&self, cx: &mut JSContext) -> DomRoot<SVGTransform> {
        let function = TransformFunction::from_matrix(Affine::IDENTITY);
        SVGTransform::new(cx, &self.owner_window(), function)
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__createSVGTransformFromMatrix>
    fn CreateSVGTransformFromMatrix(
        &self,
        cx: &mut JSContext,
        matrix: &DOMMatrix2DInit,
    ) -> Fallible<DomRoot<SVGTransform>> {
        let function = matrix_function(matrix)?;
        Ok(SVGTransform::new(cx, &self.owner_window(), function))
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__getElementById>
    fn GetElementById(&self, id: DOMString) -> Option<DomRoot<Element>> {
        let id = Atom::from(id);
        if id.is_empty() {
            return None;
        }
        self.upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .skip(1)
            .filter_map(DomRoot::downcast::<Element>)
            .find(|element| element.get_id().is_some_and(|other| other == id))
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__suspendRedraw>
    fn SuspendRedraw(&self, _: u32) -> u32 {
        1
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__unsuspendRedraw>
    fn UnsuspendRedraw(&self, _: u32) {}

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__unsuspendRedrawAll>
    fn UnsuspendRedrawAll(&self) {}

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__forceRedraw>
    fn ForceRedraw(&self) {}

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__pauseAnimations>
    fn PauseAnimations(&self) {
        let svg = self.outermost();
        svg.paused_at.set(Some(svg.drawing_time()));
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__unpauseAnimations>
    fn UnpauseAnimations(&self) {
        let svg = self.outermost();
        if let Some(time) = svg.paused_at.take() {
            let now = svg.owner_document().current_animation_timeline_value();
            svg.clock_start.set(Some(now - time));
            svg.wake_animations();
        }
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__animationsPaused>
    fn AnimationsPaused(&self) -> bool {
        self.outermost().has_stopped_clock()
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__getCurrentTime>
    fn GetCurrentTime(&self) -> Finite<f32> {
        Finite::new(self.outermost().drawing_time() as f32).unwrap_or_default()
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__SVGSVGElement__setCurrentTime>
    fn SetCurrentTime(&self, cx: &mut JSContext, seconds: Finite<f32>) {
        let svg = self.outermost();
        let time = f64::from(*seconds).max(0.);
        if svg.has_stopped_clock() {
            svg.paused_at.set(Some(time));
        } else {
            let now = svg.owner_document().current_animation_timeline_value();
            svg.clock_start.set(Some(now - time));
        }
        let document = self.owner_document();
        document.animation_manager().drawings().seek(cx, &svg);
        svg.wake_animations();
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGFitToViewBox__viewBox>
    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        self.view_box_object
            .or_init(|| SVGAnimatedRect::new(cx, self.upcast()))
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

        // Not while the attribute is parsed: copies of an element take over the parsed value.
        if *attr.namespace() == ns!() && *attr.local_name() == local_name!("viewBox") {
            let view_box = mutation
                .new_value(attr)
                .map(|value| DOMString::from(&**value));
            self.viewbox_ratio
                .set(self.ratio_from_view_box(view_box.as_ref()));
        }

        // Sanderling: once the root `<svg>` has been serialized, skip redundant XML
        // re-serialization for attributes that do not affect the serialized XML:
        // - `class`, `style`, `data-*`, `aria-*`: style changes are caught by
        //   `RecalcStyle::svg_looks_different`.
        // - `x`, `y`: omitted on the root `<svg>`.
        // - `width`, `height`: omitted on the root `<svg>`; dirty layout so natural size and box
        //   updates still trigger re-rendering via `InlineSvgs::image(id, new_svg_box)`.
        if *attr.namespace() == ns!() && self.was_serialized() {
            let name = &**attr.local_name();
            if matches!(name, "width" | "height") {
                self.upcast::<Node>().dirty(cx.no_gc(), NodeDamage::Other);
                return;
            }
            if matches!(name, "class" | "style" | "x" | "y") ||
                name.starts_with("data-") ||
                name.starts_with("aria-")
            {
                return;
            }
        }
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
