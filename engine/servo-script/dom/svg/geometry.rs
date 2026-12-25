/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: where the elements inside an inline `<svg>` are.
//!
//! They have no boxes in the layout, as the whole drawing is one image. Scripts ask for their
//! size and place all the same, charts to make room for their labels for example, and expect the
//! element below the mouse as the target of an event, not the whole drawing.

use euclid::default::{Point2D as UntypedPoint2D, Rect as UntypedRect, Size2D as UntypedSize2D};
use html5ever::LocalName;
use js::context::JSContext;
use kurbo::{Affine, BezPath, ParamCurve, ParamCurveArclen, ParamCurveNearest, Point, Rect, Shape};
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::visibility::T as Visibility;
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId};
use style::servo_arc::Arc as ServoArc;
use style::values::generics::svg::SVGPaintKind;
use svgtypes::{PointsParser, TransformListParser, TransformListToken};

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::inline_svg;
use crate::dom::svg::svgsvgelement::SVGSVGElement;

/// Elements below this are left out, so that a page cannot use up the stack.
const MAX_DEPTH: usize = 200;

/// How exact lengths and distances are, in units of the drawing.
const ACCURACY: f64 = 0.01;

type Style = Option<ServoArc<ComputedValues>>;

/// The nearest `<svg>` around an element.
pub(crate) fn owner_svg(element: &Element) -> Option<DomRoot<SVGSVGElement>> {
    element
        .upcast::<Node>()
        .ancestors()
        .map_while(DomRoot::downcast::<Element>)
        .take_while(|ancestor| {
            ancestor.is_svg_element() && &**ancestor.local_name() != "foreignObject"
        })
        .find_map(DomRoot::downcast::<SVGSVGElement>)
}

/// Whether this is inside a drawing, so that layout knows nothing of it.
pub(crate) fn is_inside_drawing(element: &Element) -> bool {
    element.is_svg_element() && owner_svg(element).is_some()
}

/// The size that percentages inside `svg` refer to.
fn viewport_size(cx: &mut JSContext, svg: &SVGSVGElement) -> (f64, f64) {
    if let Some((width, height)) = svg.view_box_size() {
        return (width as f64, height as f64);
    }
    match owner_svg(svg.upcast()) {
        None => svg
            .upcast::<Node>()
            .content_box(cx)
            .map_or((0., 0.), |content| {
                (content.size.width.to_f64_px(), content.size.height.to_f64_px())
            }),
        Some(outer) => {
            let outer = viewport_size(cx, &outer);
            let element = svg.upcast::<Element>();
            (
                attribute_length(element, "width", outer.0).unwrap_or(outer.0),
                attribute_length(element, "height", outer.1).unwrap_or(outer.1),
            )
        },
    }
}

fn viewport_around(cx: &mut JSContext, element: &Element) -> (f64, f64) {
    match owner_svg(element) {
        Some(svg) => viewport_size(cx, &svg),
        None => (0., 0.),
    }
}

fn parse_length(value: &str, percentage_basis: f64) -> Option<f64> {
    let value = value.trim();
    if let Some(percentage) = value.strip_suffix('%') {
        return Some(percentage.trim().parse::<f64>().ok()? / 100. * percentage_basis);
    }
    let number = value.strip_suffix("px").unwrap_or(value).parse::<f64>();
    number.ok().filter(|number| number.is_finite())
}

fn attribute_length(element: &Element, name: &str, percentage_basis: f64) -> Option<f64> {
    let value = element.get_attribute_string_value(&LocalName::from(name))?;
    parse_length(&value, percentage_basis)
}

/// The value of a property that is also an attribute.
fn property_length(
    element: &Element,
    style: &Style,
    (name, longhand): (&str, LonghandId),
    percentage_basis: f64,
) -> Option<f64> {
    let Some(style) = style else {
        return attribute_length(element, name, percentage_basis);
    };
    let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
    parse_length(&value, percentage_basis)
}

/// What a shape, or an image, looks like in its own units. Text and groups have none.
fn outline(element: &Element, style: &Style, viewport: (f64, f64)) -> Option<BezPath> {
    let (width, height) = viewport;
    let diagonal = ((width * width + height * height) / 2.).sqrt();
    let attribute = |name, basis| attribute_length(element, name, basis).unwrap_or(0.);
    let property = |name, longhand, basis| {
        property_length(element, style, (name, longhand), basis)
    };
    Some(match &**element.local_name() {
        "rect" | "image" => {
            let x = property("x", LonghandId::X, width).unwrap_or(0.);
            let y = property("y", LonghandId::Y, height).unwrap_or(0.);
            let width = property("width", LonghandId::Width, width).unwrap_or(0.);
            let height = property("height", LonghandId::Height, height).unwrap_or(0.);
            Rect::new(x, y, x + width.max(0.), y + height.max(0.)).to_path(ACCURACY)
        },
        "circle" | "ellipse" => {
            let center = Point::new(
                property("cx", LonghandId::Cx, width).unwrap_or(0.),
                property("cy", LonghandId::Cy, height).unwrap_or(0.),
            );
            let radii = if &**element.local_name() == "circle" {
                let radius = property("r", LonghandId::R, diagonal).unwrap_or(0.);
                (radius, radius)
            } else {
                let rx = property("rx", LonghandId::Rx, width);
                let ry = property("ry", LonghandId::Ry, height);
                // `auto` means as much as the other.
                (rx.or(ry).unwrap_or(0.), ry.or(rx).unwrap_or(0.))
            };
            kurbo::Ellipse::new(center, (radii.0.max(0.), radii.1.max(0.)), 0.).to_path(ACCURACY)
        },
        "line" => {
            let mut path = BezPath::new();
            path.move_to((attribute("x1", width), attribute("y1", height)));
            path.line_to((attribute("x2", width), attribute("y2", height)));
            path
        },
        "polyline" | "polygon" => {
            let points = element
                .get_attribute_string_value(&LocalName::from("points"))
                .unwrap_or_default();
            let mut path = BezPath::new();
            for (index, (x, y)) in PointsParser::from(&*points).enumerate() {
                if index == 0 {
                    path.move_to((x, y));
                } else {
                    path.line_to((x, y));
                }
            }
            if &**element.local_name() == "polygon" && !path.is_empty() {
                path.close_path();
            }
            path
        },
        "path" => {
            let data = element
                .get_attribute_string_value(&LocalName::from("d"))
                .unwrap_or_default();
            BezPath::from_svg(&data).unwrap_or_default()
        },
        _ => return None,
    })
}

pub(crate) fn outline_of(cx: &mut JSContext, element: &Element) -> BezPath {
    let style = element.style(cx);
    let viewport = viewport_around(cx, element);
    outline(element, &style, viewport).unwrap_or_default()
}

/// Whether there is something in the drawing for an element. Others are only used by those.
fn is_drawn(element: &Element) -> bool {
    matches!(
        &**element.local_name(),
        "a" | "circle" |
            "ellipse" |
            "g" |
            "image" |
            "line" |
            "path" |
            "polygon" |
            "polyline" |
            "rect" |
            "svg" |
            "switch" |
            "text" |
            "tspan" |
            "textPath" |
            "use"
    ) && element.is_svg_element()
}

fn is_hidden(style: &Style) -> bool {
    style
        .as_ref()
        .is_some_and(|style| style.get_box().display.is_none())
}

/// The space that an element takes up in its own units, without its strokes.
/// <https://svgwg.org/svg2-draft/coords.html#BoundingBoxes>
pub(crate) fn bounding_box(cx: &mut JSContext, element: &Element) -> Rect {
    // This also brings the styles up to date.
    element.style(cx);
    let viewport = match element.downcast::<SVGSVGElement>() {
        Some(svg) => viewport_size(cx, svg),
        None => viewport_around(cx, element),
    };
    bounds(cx, element, viewport, 0).unwrap_or(Rect::ZERO)
}

fn bounds(
    cx: &mut JSContext,
    element: &Element,
    viewport: (f64, f64),
    depth: usize,
) -> Option<Rect> {
    if depth > MAX_DEPTH {
        return None;
    }
    let style = element.style_without_reflow();
    if let Some(outline) = outline(element, &style, viewport) {
        return (!outline.is_empty()).then(|| outline.bounding_box());
    }
    match &**element.local_name() {
        "text" | "tspan" | "textPath" => {
            let (x, y, width, height) = inline_svg::text_bounds(cx, element, None)?;
            let (x, y) = (x as f64, y as f64);
            Some(Rect::new(x, y, x + width as f64, y + height as f64))
        },
        "use" => {
            let link = element
                .get_attribute_string_value(&LocalName::from("href"))
                .or_else(|| element.get_attribute_string_value(&LocalName::from("xlink:href")))?;
            let id = DOMString::from(link.trim().strip_prefix('#')?);
            let target = element
                .owner_document()
                .GetElementById(cx, id)
                .filter(|target| target.is_svg_element())?;
            let target_bounds = bounds(cx, &target, viewport, depth + 1)?;
            let x = property_length(element, &style, ("x", LonghandId::X), viewport.0);
            let y = property_length(element, &style, ("y", LonghandId::Y), viewport.1);
            let transform = Affine::translate((x.unwrap_or(0.), y.unwrap_or(0.))) *
                own_transform(cx, &target, viewport);
            Some(transform.transform_rect_bbox(target_bounds))
        },
        _ => {
            let children: Vec<_> = element
                .upcast::<Node>()
                .children()
                .filter_map(DomRoot::downcast::<Element>)
                .collect();
            let mut all: Option<Rect> = None;
            for child in children {
                if !is_drawn(&child) || is_hidden(&child.style_without_reflow()) {
                    continue;
                }
                let child_viewport = match child.downcast::<SVGSVGElement>() {
                    Some(svg) => viewport_size(cx, svg),
                    None => viewport,
                };
                let Some(child_bounds) = bounds(cx, &child, child_viewport, depth + 1) else {
                    continue;
                };
                let transform = own_transform(cx, &child, viewport);
                let child_bounds = transform.transform_rect_bbox(child_bounds);
                all = Some(all.map_or(child_bounds, |all| all.union(child_bounds)));
            }
            all
        },
    }
}

/// From the units inside an element to those around it. For an `<svg>`, `viewBox` is part of it.
fn own_transform(cx: &mut JSContext, element: &Element, viewport: (f64, f64)) -> Affine {
    if let Some(svg) = element.downcast::<SVGSVGElement>() {
        let (x, y, width, height) = (
            attribute_length(element, "x", viewport.0).unwrap_or(0.),
            attribute_length(element, "y", viewport.1).unwrap_or(0.),
            attribute_length(element, "width", viewport.0).unwrap_or(viewport.0),
            attribute_length(element, "height", viewport.1).unwrap_or(viewport.1),
        );
        return Affine::translate((x, y)) * svg.view_box_transform(width, height);
    }
    if let Some(style) = element.style_without_reflow() {
        let boundaries = |cx: &mut JSContext| {
            let bounds = bounds(cx, element, viewport, 1).unwrap_or(Rect::ZERO);
            UntypedRect::new(
                UntypedPoint2D::new(bounds.x0 as f32, bounds.y0 as f32),
                UntypedSize2D::new(bounds.width() as f32, bounds.height() as f32),
            )
        };
        let size = (viewport.0 as f32, viewport.1 as f32);
        if let Some(matrix) = inline_svg::css_transform(&style, size, || boundaries(cx)) {
            return Affine::new(matrix.map(f64::from));
        }
    }
    transform_attribute(element)
        .iter()
        .fold(Affine::IDENTITY, |all, item| all * item.matrix())
}

/// One function in the attribute `transform`.
#[derive(Clone, Copy)]
pub(crate) struct TransformItem(TransformListToken);

impl TransformItem {
    pub(crate) fn matrix(&self) -> Affine {
        match self.0 {
            TransformListToken::Matrix { a, b, c, d, e, f } => Affine::new([a, b, c, d, e, f]),
            TransformListToken::Translate { tx, ty } => Affine::translate((tx, ty)),
            TransformListToken::Scale { sx, sy } => Affine::scale_non_uniform(sx, sy),
            TransformListToken::Rotate { angle } => Affine::rotate(angle.to_radians()),
            TransformListToken::SkewX { angle } => Affine::skew(angle.to_radians().tan(), 0.),
            TransformListToken::SkewY { angle } => Affine::skew(0., angle.to_radians().tan()),
        }
    }

    /// The number of its kind in `SVGTransform`, and its angle.
    pub(crate) fn kind_and_angle(&self) -> (u16, f64) {
        match self.0 {
            TransformListToken::Matrix { .. } => (1, 0.),
            TransformListToken::Translate { .. } => (2, 0.),
            TransformListToken::Scale { .. } => (3, 0.),
            TransformListToken::Rotate { angle } => (4, angle),
            TransformListToken::SkewX { angle } => (5, angle),
            TransformListToken::SkewY { angle } => (6, angle),
        }
    }
}

/// What the attribute `transform` says. Nothing if there is a mistake in it.
pub(crate) fn transform_attribute(element: &Element) -> Vec<TransformItem> {
    let name = match &**element.local_name() {
        "linearGradient" | "radialGradient" => "gradientTransform",
        "pattern" => "patternTransform",
        _ => "transform",
    };
    let Some(value) = element.get_attribute_string_value(&LocalName::from(name)) else {
        return Vec::new();
    };
    TransformListParser::from(&*value)
        .map(|token| token.map(TransformItem))
        .collect::<Result<_, _>>()
        .unwrap_or_default()
}

/// From the units inside `element` to those of the nearest `<svg>`, or to the pixels of the
/// page's visible part.
/// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getScreenCTM>
pub(crate) fn matrix(cx: &mut JSContext, element: &Element, to_screen: bool) -> Option<Affine> {
    element.style(cx)?;
    let mut matrix = Affine::IDENTITY;
    let mut current = DomRoot::from_ref(element);
    loop {
        let Some(owner) = owner_svg(&current) else {
            // This is the outermost one, which has a box in the page.
            let svg = current.downcast::<SVGSVGElement>()?;
            let content = svg.upcast::<Node>().content_box(cx)?;
            let (width, height) = (
                content.size.width.to_f64_px(),
                content.size.height.to_f64_px(),
            );
            matrix = svg.view_box_transform(width, height) * matrix;
            if to_screen {
                let origin = (content.origin.x.to_f64_px(), content.origin.y.to_f64_px());
                matrix = Affine::translate(origin) * matrix;
            }
            return Some(matrix);
        };
        let viewport = viewport_size(cx, &owner);
        matrix = own_transform(cx, &current, viewport) * matrix;
        if !to_screen && current.is::<SVGSVGElement>() {
            return Some(matrix);
        }
        current = current.upcast::<Node>().GetParentElement()?;
    }
}

/// What `getBoundingClientRect()` says of an element inside a drawing.
pub(crate) fn client_rect(cx: &mut JSContext, element: &Element) -> Option<Rect> {
    if !is_drawn(element) {
        return None;
    }
    let matrix = matrix(cx, element, true)?;
    let is_shown = element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::No)
        .filter_map(DomRoot::downcast::<Element>)
        .take_while(|ancestor| ancestor.is_svg_element())
        .all(|ancestor| is_drawn(&ancestor) && !is_hidden(&ancestor.style_without_reflow()));
    is_shown.then(|| matrix.transform_rect_bbox(bounding_box(cx, element)))
}

/// The element of a drawing that is at a point of the page's visible part, for the target of
/// events. This expects that layout is up to date, and does not look at clips and masks.
pub(crate) fn element_at(
    cx: &mut JSContext,
    svg: &SVGSVGElement,
    x: f32,
    y: f32,
) -> Option<DomRoot<Element>> {
    if owner_svg(svg.upcast()).is_some() {
        return None;
    }
    let element = svg.upcast::<Element>();
    // The common case of a drawing that takes no part in events.
    let first_child = element.upcast::<Node>().GetFirstChild();
    first_child.as_ref()?;
    let matrix = matrix(cx, element, true)?;
    let viewport = viewport_size(cx, svg);
    let point = invert(matrix)? * Point::new(x as f64, y as f64);
    child_at(cx, element, viewport, point, 0)
}

fn invert(matrix: Affine) -> Option<Affine> {
    let determinant = matrix.determinant();
    (determinant != 0. && determinant.is_finite()).then(|| matrix.inverse())
}

fn child_at(
    cx: &mut JSContext,
    parent: &Element,
    viewport: (f64, f64),
    point: Point,
    depth: usize,
) -> Option<DomRoot<Element>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let children: Vec<_> = parent
        .upcast::<Node>()
        .rev_children()
        .filter_map(DomRoot::downcast::<Element>)
        .collect();
    for child in children {
        // Later elements are drawn over earlier ones.
        if !is_drawn(&child) {
            continue;
        }
        let style = child.style_without_reflow();
        if style.is_none() || is_hidden(&style) {
            continue;
        }
        let Some(inverse) = invert(own_transform(cx, &child, viewport)) else {
            continue;
        };
        let point = inverse * point;
        let found = match &**child.local_name() {
            "g" | "a" | "switch" | "svg" => {
                let viewport = match child.downcast::<SVGSVGElement>() {
                    Some(svg) => viewport_size(cx, svg),
                    None => viewport,
                };
                child_at(cx, &child, viewport, point, depth + 1)
            },
            _ => is_hit(cx, &child, &style, viewport, point).then_some(child),
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Which parts of an element take the events of the mouse, by the attribute `pointer-events`. Of
/// the values that are only for SVG, the style system knows none.
/// <https://svgwg.org/svg2-draft/interact.html#PointerEventsProperty>
fn pointer_events(element: &Element) -> Option<String> {
    let name = LocalName::from("pointer-events");
    let mut current = Some(DomRoot::from_ref(element));
    while let Some(element) = current.filter(|element| element.is_svg_element()) {
        if let Some(value) = element.get_attribute_string_value(&name) {
            return Some(value.trim().to_owned());
        }
        current = element.upcast::<Node>().GetParentElement();
    }
    None
}

fn is_hit(
    cx: &mut JSContext,
    element: &Element,
    style: &Style,
    viewport: (f64, f64),
    point: Point,
) -> bool {
    let Some(style_values) = style else {
        return false;
    };
    let mode = pointer_events(element);
    let mode = mode.as_deref().unwrap_or("auto");
    if mode == "none" ||
        style_values.get_inherited_ui().pointer_events == PointerEvents::None
    {
        return false;
    }
    let ignores_visibility = matches!(mode, "all" | "fill" | "stroke" | "painted");
    if !ignores_visibility &&
        style_values.get_inherited_box().visibility != Visibility::Visible
    {
        return false;
    }

    let svg = style_values.get_inherited_svg();
    let has_fill = !matches!(svg.fill.kind, SVGPaintKind::None);
    let has_stroke = !matches!(svg.stroke.kind, SVGPaintKind::None);
    let (fill, stroke) = match mode {
        "all" | "visible" => (true, true),
        "fill" | "visibleFill" => (true, false),
        "stroke" | "visibleStroke" => (false, true),
        _ => (has_fill, has_stroke),
    };

    let name = &**element.local_name();
    let Some(outline) = outline(element, style, viewport) else {
        // Text counts with the space between its letters.
        return bounds(cx, element, viewport, 0).is_some_and(|bounds| bounds.contains(point));
    };
    if outline.is_empty() {
        return false;
    }
    let width = style_values
        .computed_value_to_string(PropertyDeclarationId::Longhand(LonghandId::StrokeWidth));
    let half_width = if stroke {
        parse_length(&width, viewport.0).unwrap_or(1.).max(0.) / 2.
    } else {
        0.
    };
    let box_with_stroke = outline.bounding_box().inflate(half_width, half_width);
    if !box_with_stroke.contains(point) {
        return false;
    }
    if name == "image" {
        return true;
    }
    if fill && name != "line" && is_inside(&outline, style, point) {
        return true;
    }
    half_width > 0. && is_near(&outline, point, half_width)
}

fn is_inside(outline: &BezPath, style: &Style, point: Point) -> bool {
    let is_even_odd = style.as_ref().is_some_and(|style| {
        let fill_rule = PropertyDeclarationId::Longhand(LonghandId::FillRule);
        style.computed_value_to_string(fill_rule) == "evenodd"
    });
    let winding = outline.winding(point);
    if is_even_odd {
        winding % 2 != 0
    } else {
        winding != 0
    }
}

fn is_near(outline: &BezPath, point: Point, distance: f64) -> bool {
    outline
        .segments()
        .any(|segment| segment.nearest(point, ACCURACY).distance_sq <= distance * distance)
}

/// Whether a point is on the filled part of a shape, whatever its paint.
pub(crate) fn is_point_in_fill(cx: &mut JSContext, element: &Element, x: f64, y: f64) -> bool {
    let outline = outline_of(cx, element);
    is_inside(&outline, &element.style_without_reflow(), Point::new(x, y))
}

pub(crate) fn is_point_in_stroke(cx: &mut JSContext, element: &Element, x: f64, y: f64) -> bool {
    let outline = outline_of(cx, element);
    let width = element.style_without_reflow().and_then(|style| {
        let stroke_width = PropertyDeclarationId::Longhand(LonghandId::StrokeWidth);
        parse_length(&style.computed_value_to_string(stroke_width), 0.)
    });
    is_near(&outline, Point::new(x, y), width.unwrap_or(1.) / 2.)
}

pub(crate) fn length(outline: &BezPath) -> f64 {
    outline
        .segments()
        .map(|segment| segment.arclen(ACCURACY))
        .sum()
}

/// The point that is so far along an outline.
pub(crate) fn point_at_length(outline: &BezPath, distance: f64) -> Point {
    let mut rest = distance.max(0.);
    let mut last = Point::ZERO;
    for segment in outline.segments() {
        let length = segment.arclen(ACCURACY);
        if rest <= length && length > 0. {
            return segment.eval(segment.inv_arclen(rest, ACCURACY));
        }
        rest -= length;
        last = segment.eval(1.);
    }
    last
}
