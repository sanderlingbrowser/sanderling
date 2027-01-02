/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: writes an inline `<svg>` as a document of its own, for the library that draws SVG.
//!
//! That library knows nothing of the page's stylesheets, so the computed style of each element is
//! written into it. Elements of the page that the drawing refers to are written too. The size of
//! the outer element is left out, as it is drawn for the box that layout gives it. The HTML inside
//! of a `<foreignObject>` is left out too: layout puts it over the drawing (`foreign_objects.rs`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::panic::AssertUnwindSafe;

use bitflags::bitflags;
use euclid::default::{Point2D, Rect, Size2D};
use html5ever::{LocalName, local_name, ns};
use icu_locale_core::subtags::Language;
use js::context::JSContext;
use kurbo::Affine;
use percent_encoding::percent_decode_str;
use resvg::usvg;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use style::color::{AbsoluteColor, ColorFlags, ColorSpace};
use style::computed_values::mix_blend_mode::T as MixBlendMode;
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId, PropertyId};
use style::values::computed::url::{ComputedUrl, UrlOrNone};
use style::values::computed::{
    CSSPixelLength, Color, FillRule, LengthPercentage, SVGPaint, StrokeLinecap, StrokeLinejoin,
    TextAnchor, TransformBox, VectorEffect, Visibility,
};
use style::values::generics::basic_shape::ClipPath;
use style::values::generics::length::{GenericLengthPercentageOrAuto, GenericSize};
use style::values::generics::svg::{
    GenericSVGLength, GenericSVGOpacity, GenericSVGStrokeDashArray, SVGPaintKind,
};
use style::values::generics::transform::{GenericRotate, GenericScale, GenericTranslate};
use style::values::resolved;
use style_traits::{CssWriter, ToCss};

use crate::dom::bindings::codegen::Bindings::DocumentFragmentBinding::DocumentFragmentMethods;
use crate::dom::bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::Element;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::geometry::matrix_of_attribute;
use crate::dom::svg::svganimationelement::MOTION;
use crate::dom::svg::svgelement::{SVGElement, SVGValues, drawn_attribute};
use crate::dom::svg::svgimageelement::SVGImageElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::text::Text;

/// Elements below this are left out, so that a page cannot use up the stack.
const MAX_DEPTH: usize = 200;

bitflags! {
    /// Sanderling: stack bitset of SVG attributes already written on the current element,
    /// replacing a per-element `FxHashSet<String>` and per-attribute `String` allocations.
    #[derive(Clone, Copy, Default)]
    struct WrittenAttrs: u32 {
        const CX = 1 << 0;
        const CY = 1 << 1;
        const R = 1 << 2;
        const RX = 1 << 3;
        const RY = 1 << 4;
        const X = 1 << 5;
        const Y = 1 << 6;
        const WIDTH = 1 << 7;
        const HEIGHT = 1 << 8;
        const XLINK_HREF = 1 << 9;
        const PICTURE = 1 << 10;
        const COLOR = 1 << 11;
        const FILL = 1 << 12;
        const STROKE = 1 << 13;
        const FILL_OPACITY = 1 << 14;
        const FILL_RULE = 1 << 15;
        const STROKE_OPACITY = 1 << 16;
        const STROKE_WIDTH = 1 << 17;
        const STROKE_LINECAP = 1 << 18;
        const STROKE_LINEJOIN = 1 << 19;
        const STROKE_MITERLIMIT = 1 << 20;
        const STROKE_DASHARRAY = 1 << 21;
        const STROKE_DASHOFFSET = 1 << 22;
        const VISIBILITY = 1 << 23;
        const OPACITY = 1 << 24;
        const DISPLAY = 1 << 25;
        const TRANSFORM = 1 << 26;

        const INHERITED_STYLE = Self::FILL_OPACITY.bits() |
            Self::FILL_RULE.bits() |
            Self::STROKE_OPACITY.bits() |
            Self::STROKE_WIDTH.bits() |
            Self::STROKE_LINECAP.bits() |
            Self::STROKE_LINEJOIN.bits() |
            Self::STROKE_MITERLIMIT.bits() |
            Self::STROKE_DASHARRAY.bits() |
            Self::STROKE_DASHOFFSET.bits();
    }
}

impl WrittenAttrs {
    #[inline]
    fn from_attr_name(name: &str) -> Option<Self> {
        Some(match name {
            "cx" => Self::CX,
            "cy" => Self::CY,
            "r" => Self::R,
            "rx" => Self::RX,
            "ry" => Self::RY,
            "x" => Self::X,
            "y" => Self::Y,
            "width" => Self::WIDTH,
            "height" => Self::HEIGHT,
            "xlink:href" => Self::XLINK_HREF,
            "color" => Self::COLOR,
            "fill" => Self::FILL,
            "stroke" => Self::STROKE,
            "fill-opacity" => Self::FILL_OPACITY,
            "fill-rule" => Self::FILL_RULE,
            "stroke-opacity" => Self::STROKE_OPACITY,
            "stroke-width" => Self::STROKE_WIDTH,
            "stroke-linecap" => Self::STROKE_LINECAP,
            "stroke-linejoin" => Self::STROKE_LINEJOIN,
            "stroke-miterlimit" => Self::STROKE_MITERLIMIT,
            "stroke-dasharray" => Self::STROKE_DASHARRAY,
            "stroke-dashoffset" => Self::STROKE_DASHOFFSET,
            "visibility" => Self::VISIBILITY,
            "opacity" => Self::OPACITY,
            "display" => Self::DISPLAY,
            "transform" => Self::TRANSFORM,
            _ => return None,
        })
    }
}

/// What a `style` attribute can say that is not among the computed styles here.
const FROM_STYLE_ATTRIBUTE: [&str; 9] = [
    "mask",
    "mask-type",
    "marker",
    "color-interpolation-filters",
    "dominant-baseline",
    "alignment-baseline",
    "baseline-shift",
    "text-decoration",
    "word-spacing",
];

/// The attributes that have something to do with how much space text needs.
const MEASURED_ATTRIBUTES: [&str; 14] = [
    "id",
    "x",
    "y",
    "dx",
    "dy",
    "rotate",
    "textLength",
    "lengthAdjust",
    "xml:space",
    "href",
    "xlink:href",
    "startOffset",
    "d",
    "baseline-shift",
];

pub(crate) fn serialize(cx: &mut JSContext, svg: &Element) -> String {
    let mut page = svg.owner_document().url().into_url();
    page.set_fragment(None);
    let mut writer = Writer {
        // Sanderling: preallocate to avoid early geometric reallocations on typical inline SVGs.
        xml: String::with_capacity(512),
        page: page.into(),
        ..Default::default()
    };
    writer.root = DomRoot::downcast(DomRoot::from_ref(svg));
    writer.sized = writer.root.clone();
    writer.viewport = writer.root.as_ref().and_then(|svg| svg.view_box_size());
    writer.element(svg, None, 0);

    let mut others = writer.others(cx, svg);
    for (_, element) in &writer.sprite_elements {
        others.push_str(element);
    }
    if !others.is_empty() {
        let end = writer.xml.rfind("</svg>").unwrap_or(writer.xml.len());
        writer.xml.reserve(others.len() + "<defs></defs>".len());
        writer.xml.insert_str(end, "</defs>");
        writer.xml.insert_str(end, &others);
        writer.xml.insert_str(end, "<defs>");
    }
    writer.xml
}

/// Writes a `<filter>`, and what it refers to, for a box of the page that uses it. Nothing if this is
/// another element.
pub(crate) fn serialize_filter(cx: &mut JSContext, filter: &Element) -> Option<String> {
    if !filter.is_svg_element() || &**filter.local_name() != "filter" {
        return None;
    }
    let mut page = filter.owner_document().url().into_url();
    page.set_fragment(None);
    let mut writer = Writer {
        page: page.into(),
        ..Default::default()
    };
    writer.element(filter, None, 1);
    let others = writer.others(cx, filter);
    writer.xml.push_str(&others);
    Some(writer.xml)
}

/// Whether this is a `<switch>` that shows the HTML in its `<foreignObject>`, which layout does,
/// and so not what is there for software without HTML.
fn shows_foreign_object(element: &Element) -> bool {
    &**element.local_name() == "switch" &&
        element
            .upcast::<Node>()
            .children()
            .find_map(DomRoot::downcast::<Element>)
            .is_some_and(|child| &**child.local_name() == "foreignObject")
}

pub(super) fn find(cx: &mut JSContext, svg: &Element, id: &str) -> Option<DomRoot<Element>> {
    let node = svg.upcast::<Node>();
    let id = DOMString::from(id);
    node.containing_shadow_root()
        .and_then(|root| {
            root.upcast::<DocumentFragment>()
                .GetElementById(cx, id.clone())
        })
        .or_else(|| node.owner_doc().GetElementById(cx, id))
        .filter(|element| element.is_svg_element())
}

#[derive(Default)]
struct Writer {
    xml: String,
    /// Sanderling: reusable buffer for the current element's `style="..."` attribute so we don't
    /// allocate a new `String` for every element in the SVG tree.
    style_buf: String,
    /// The ids of the elements that are written.
    ids: FxHashSet<String>,
    /// The ids that are referred to.
    wanted: Vec<String>,
    /// The size of the innermost `<svg>` in its own units. Nothing if that is the size of the box
    /// of the outermost, which is only looked up if something depends on it.
    viewport: Option<(f32, f32)>,
    /// The element with that box.
    sized: Option<DomRoot<SVGSVGElement>>,
    /// Whether this only finds out how much space the outermost element needs.
    is_measuring: bool,
    /// Whether only the size of text counts, so that text that is not to be seen has one too.
    is_text_measured: bool,
    /// The address of the page without what comes after `#`.
    page: String,
    /// The outermost element, if it is to be drawn and not measured.
    root: Option<DomRoot<SVGSVGElement>>,
    /// Elements of other files that are referred to, by their ids here.
    sprite_elements: Vec<(String, String)>,
}

impl Writer {
    /// What the drawing refers to in other places of the page, and what that refers to.
    fn others(&mut self, cx: &mut JSContext, place: &Element) -> String {
        let mut others = String::new();
        while let Some(id) = self.wanted.pop() {
            if self.ids.contains(&id) {
                continue;
            }
            if let Some(element) = find(cx, place, &id) {
                let main = std::mem::take(&mut self.xml);
                self.element(&element, None, 1);
                others.push_str(&std::mem::replace(&mut self.xml, main));
            }
            // Also if there is none, or it has another id by now, to not look for it again.
            self.ids.insert(id);
        }
        others
    }

    fn element(&mut self, element: &Element, parent: Option<&ComputedValues>, depth: usize) {
        let name = element.local_name();
        if !element.is_svg_element() ||
            depth > MAX_DEPTH ||
            !is_plain_name(name) ||
            matches!(
                &**name,
                "script" | "animate" | "set" | "animateTransform" | "animateMotion" | "mpath"
            ) ||
            &**name == "foreignObject"
        {
            return;
        }
        let is_root = depth == 0;
        self.xml.push('<');
        self.xml.push_str(name);
        if is_root {
            self.xml.push_str(
                " xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"",
            );
        }

        let style = element.style_without_reflow();
        self.style_buf.clear();
        let mut written = WrittenAttrs::empty();
        // The box that percentages of the transforms refer to.
        let viewport = self.viewport;
        let svg = element.downcast::<SVGSVGElement>();
        let view_box = svg.and_then(|svg| svg.view_box_size());
        let is_measured = std::mem::take(&mut self.is_measuring);
        let animated = element
            .downcast::<SVGElement>()
            .map(SVGElement::animated_values)
            .unwrap_or_default();
        // The layout of the page turns and moves the outermost element, unless that is animated.
        let is_moved_by_layout =
            is_root && animated.get("transform").is_none() && animated.get(MOTION).is_none();
        let has_transform = is_measured ||
            is_moved_by_layout ||
            !is_root &&
                style
                    .as_ref()
                    .is_some_and(|style| self.write_transform(element, style, depth, &animated));
        if let Some(style) = &style {
            write_geometry(&mut self.xml, element, style, &mut written);
        }
        if !has_transform {
            self.write_animated_transform(element, &animated, &mut written);
        }
        // The transform of an `<svg>` itself is about the units around it.
        if view_box.is_some() {
            self.viewport = view_box;
        } else if svg.is_some() && !is_root {
            self.viewport = self.nested_viewport(element);
        }
        // Attributes that only an animation sets.
        for (name, value) in &animated.0 {
            let is_there = element
                .get_attribute_string_value(&LocalName::from(&**name))
                .is_some();
            if is_there ||
                self.is_text_measured ||
                name == MOTION ||
                name == "style" ||
                name == "id" ||
                name == "href" ||
                name.starts_with("on") ||
                is_root && matches!(&**name, "width" | "height" | "x" | "y") ||
                has_transform && name == "transform" ||
                !is_plain_name(name)
            {
                continue;
            }
            if let Some(flag) = WrittenAttrs::from_attr_name(name) {
                if written.contains(flag) {
                    continue;
                }
                written.insert(flag);
            }
            let value = &*local_urls(&self.page, value);
            want_urls(&mut self.wanted, value);
            _ = write!(self.xml, " {name}=\"");
            escape(&mut self.xml, value);
            self.xml.push('"');
        }
        for attribute in element.attrs().borrow().iter() {
            let local_name = &**attribute.local_name();
            let is_link = local_name == "xlink:href" || *attribute.namespace() == ns!(xlink);
            let name = match *attribute.namespace() {
                _ if is_link && local_name.ends_with("href") => "xlink:href",
                ns!() if is_plain_name(local_name) => local_name,
                ns!(xml) if local_name == "space" => "xml:space",
                _ => continue,
            };
            if self.is_text_measured && !MEASURED_ATTRIBUTES.contains(&name) {
                continue;
            }
            let value = &**attribute.value();
            let value = animated.get(local_name).unwrap_or(value);
            let value = &*local_urls(&self.page, value);
            // The layout of the page takes care of the outer element's own style and size.
            if is_root && matches!(name, "width" | "height" | "preserveAspectRatio" | "x" | "y") {
                continue;
            }
            // The library is not as strict with commas.
            if has_transform && matches!(name, "transform" | "transform-origin") ||
                name == "transform" && has_comma_too_many(value)
            {
                continue;
            }
            if name == "style" {
                if !is_root {
                    for declaration in value.split(';') {
                        let name = declaration.split(':').next().unwrap_or_default().trim();
                        if FROM_STYLE_ATTRIBUTE.contains(&name) && !declaration.contains("var(") {
                            self.style_buf.push_str(declaration);
                            self.style_buf.push(';');
                        }
                    }
                }
                continue;
            }
            // Event handlers and notes for scripts, and names that are there twice, which XML does
            // not allow. Scripts often set `xmlns` as if it was an attribute like the others.
            if name == "xmlns" ||
                name.starts_with("on") ||
                name.starts_with("data-") ||
                name.starts_with("aria-")
            {
                continue;
            }
            if let Some(flag) = WrittenAttrs::from_attr_name(name) {
                if written.contains(flag) {
                    continue;
                }
                written.insert(flag);
            }
            match name {
                "id" => {
                    self.ids.insert(value.to_owned());
                },
                "href" | "xlink:href" => {
                    let value = value.trim();
                    if let Some(image) = element.downcast::<SVGImageElement>() &&
                        image.fetches_picture()
                    {
                        // Without an address, the library leaves the element out.
                        if let Some(address) = image.picture_for(self.root.as_deref()) &&
                            !written.contains(WrittenAttrs::PICTURE)
                        {
                            written.insert(WrittenAttrs::PICTURE);
                            _ = write!(self.xml, " xlink:href=\"{address}\"");
                        }
                        continue;
                    }
                    if let Some(id) = value.strip_prefix('#') {
                        self.wanted.push(id.to_owned());
                    } else if &**element.local_name() == "use" {
                        let id = self.other_file(element, value).unwrap_or_default();
                        self.xml.push_str(" xlink:href=\"#");
                        escape(&mut self.xml, &id);
                        self.xml.push('"');
                        continue;
                    }
                },
                _ => want_urls(&mut self.wanted, value),
            }
            self.xml.push(' ');
            self.xml.push_str(name);
            self.xml.push_str("=\"");
            escape(&mut self.xml, value);
            self.xml.push('"');
        }
        if self.style_buf.contains("url(") {
            let rewritten = match local_urls(&self.page, &self.style_buf) {
                Cow::Owned(rewritten) => Some(rewritten),
                Cow::Borrowed(_) => None,
            };
            if let Some(rewritten) = rewritten {
                self.style_buf = rewritten;
            }
        }
        want_urls(&mut self.wanted, &self.style_buf);

        if self.is_text_measured {
            self.style_buf.clear();
            write_text_style(&mut self.style_buf, style.as_deref());
        } else if let Some(style) = &style {
            let is_text = matches!(&**name, "text" | "tspan" | "textPath");
            let style_start = self.style_buf.len();
            write_style(&mut self.style_buf, style, parent, written, is_root, is_text);
            // The addresses of filters are written as they are, and with that of the page.
            if let Cow::Owned(local) = local_urls(&self.page, &self.style_buf[style_start..]) {
                self.style_buf.truncate(style_start);
                self.style_buf.push_str(&local);
            }
            want_urls(&mut self.wanted, &self.style_buf[style_start..]);
        }
        if !self.style_buf.is_empty() {
            self.xml.push_str(" style=\"");
            escape(&mut self.xml, &self.style_buf);
            self.xml.push('"');
        }
        self.xml.push('>');

        let is_foreign = !self.is_measuring && shows_foreign_object(element);
        for child in element.upcast::<Node>().children() {
            if is_foreign {
                break;
            }
            if let Some(child) = child.downcast::<Element>() {
                self.element(child, style.as_deref().or(parent), depth + 1);
            } else if child.is::<Text>() {
                let text = child.downcast::<CharacterData>().unwrap();
                let text = text.data();
                if let Some(style) = &style &&
                    matches!(&**name, "text" | "tspan" | "textPath" | "a")
                {
                    load_fonts(element, style, &text);
                }
                escape(&mut self.xml, &text);
            }
        }
        self.xml.push_str("</");
        self.xml.push_str(name);
        self.xml.push('>');
        self.viewport = viewport;
    }

    /// Finds what a `<use>` refers to that has more than an id in its address. Returns the id here.
    fn other_file(&mut self, element: &Element, address: &str) -> Option<String> {
        let document = element.owner_document();
        let url = document.base_url().join(address).ok()?;
        if !self.page.is_empty() &&
            let Some(id) = url
                .as_str()
                .strip_prefix(&*self.page)
                .and_then(|id| id.strip_prefix('#'))
        {
            let id = percent_decode_str(id).decode_utf8_lossy().into_owned();
            self.wanted.push(id.clone());
            return Some(id);
        }
        document.sprite_element(self.root.as_deref(), url, &mut self.sprite_elements)
    }

    /// Writes the transform that stylesheets give to an element, as an attribute. Returns whether
    /// there is one. If not, the attribute of the element itself counts.
    fn write_transform(
        &mut self,
        element: &Element,
        style: &ComputedValues,
        depth: usize,
        animated: &SVGValues,
    ) -> bool {
        let attribute = || {
            let value = drawn_attribute(element, &LocalName::from("transform"))?;
            Some(matrix_of_attribute(&value))
        };
        let bounds = |stroke| {
            let (x, y, width, height) = self.bounds(element, depth, stroke);
            Rect::new(Point2D::new(x, y), Size2D::new(width, height))
        };
        let viewport = || self.viewport_size();
        let Some([a, b, c, d, e, f]) = css_transform(style, attribute, viewport, bounds) else {
            return false;
        };
        let motion = animated.get(MOTION).unwrap_or_default();
        _ = write!(
            self.xml,
            " transform=\"{motion} matrix({a} {b} {c} {d} {e} {f})\""
        );
        true
    }

    fn viewport_size(&self) -> (f32, f32) {
        self.viewport
            .or_else(|| Some(self.sized.as_ref()?.drawn_box_size()))
            .unwrap_or_default()
    }

    /// The size of an `<svg>` inside of another one, without a `viewBox`.
    fn nested_viewport(&self, element: &Element) -> Option<(f32, f32)> {
        let length = |name: &str| {
            let value = drawn_attribute(element, &LocalName::from(name))?;
            let value = value.trim();
            match value.strip_suffix('%') {
                Some(value) => value.parse::<f32>().ok().map(|part| (part / 100., true)),
                None => {
                    let value = value.strip_suffix("px").unwrap_or(value);
                    value.parse::<f32>().ok().map(|length| (length, false))
                },
            }
            .filter(|(length, _)| length.is_finite())
        };
        let (width, height) = (length("width"), length("height"));
        if width.is_none() && height.is_none() {
            return self.viewport;
        }
        let around = match (width, height) {
            (Some((_, false)), Some((_, false))) => (0., 0.),
            _ => self.viewport_size(),
        };
        let resolve = |length: Option<(f32, bool)>, around: f32| match length {
            Some((part, true)) => part * around,
            Some((length, false)) => length,
            None => around,
        };
        Some((resolve(width, around.0), resolve(height, around.1)))
    }

    /// Writes the way that `<animateMotion>` moves an element, together with its own transform.
    fn write_animated_transform(
        &mut self,
        element: &Element,
        animated: &SVGValues,
        written: &mut WrittenAttrs,
    ) {
        let Some(motion) = animated.get(MOTION) else {
            return;
        };
        let own = element.get_attribute_string_value(&LocalName::from("transform"));
        let own = animated.get("transform").or(own.as_deref());
        _ = write!(self.xml, " transform=\"{motion} ");
        escape(&mut self.xml, own.unwrap_or_default());
        self.xml.push('"');
        written.insert(WrittenAttrs::TRANSFORM);
    }

    /// The space that an element takes up without its own transform: x, y, width, height. If
    /// `stroke` is given, with strokes, which are that wide at the element itself.
    fn bounds(&self, element: &Element, depth: usize, stroke: Option<f32>) -> (f32, f32, f32, f32) {
        let number = |name: &LocalName| {
            drawn_attribute(element, name).and_then(|value| value.trim().parse::<f32>().ok())
        };
        let round = |rx: Option<f32>, ry: Option<f32>| {
            let (x, y) = (
                number(&local_name!("cx")).unwrap_or(0.),
                number(&local_name!("cy")).unwrap_or(0.),
            );
            rx.zip(ry)
                .map(|(rx, ry)| (x - rx, y - ry, 2. * rx, 2. * ry))
        };
        let simple = match &**element.local_name() {
            "circle" => round(number(&local_name!("r")), number(&local_name!("r"))),
            "ellipse" => round(number(&local_name!("rx")), number(&local_name!("ry"))),
            "rect" | "image" => number(&local_name!("width"))
                .zip(number(&local_name!("height")))
                .map(|(width, height)| {
                    let (x, y) = (
                        number(&local_name!("x")).unwrap_or(0.),
                        number(&local_name!("y")).unwrap_or(0.),
                    );
                    (x, y, width, height)
                }),
            _ => None,
        };
        if let Some((x, y, width, height)) = simple {
            let around = stroke.unwrap_or(0.) / 2.;
            let more = 2. * around;
            return (x - around, y - around, width + more, height + more);
        }

        // The drawing library knows about the others.
        let mut writer = Writer {
            is_measuring: true,
            viewport: self.viewport,
            sized: self.sized.clone(),
            ..Default::default()
        };
        writer.element(element, None, depth.max(1));
        let hash = {
            let mut hasher = FxHasher::default();
            writer.xml.hash(&mut hasher);
            stroke.is_some().hash(&mut hasher);
            hasher.finish()
        };
        BOUNDS.with_borrow_mut(|known| {
            if known.len() > MAX_BOUNDS {
                known.clear();
            }
            *known.entry(hash).or_insert_with(|| {
                let mut options = usvg::Options::default();
                // Pictures count with their own size.
                options.image_href_resolver.resolve_string = Box::new(|_, _| None);
                measure(&writer.xml, &options, stroke.is_some()).unwrap_or_default()
            })
        })
    }

    fn text_style(&mut self, element: &Element) {
        let style = element.style_without_reflow();
        self.style_buf.clear();
        write_text_style(&mut self.style_buf, style.as_deref());
        self.xml.push_str(" style=\"");
        escape(&mut self.xml, &self.style_buf);
        self.xml.push('"');
    }
}

/// Makes `url(#id)` of `url(address-of-the-page#id)`, which scripts write for pages with a
/// `<base>`. The library that draws the SVG only knows the first.
fn local_urls<'a>(page: &str, value: &'a str) -> Cow<'a, str> {
    if page.is_empty() || !value.contains("url(") || !value.contains(page) {
        return Cow::Borrowed(value);
    }
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once("url(") {
        result.push_str(before);
        let (url, next) = after.split_once(')').unwrap_or((after, ""));
        let address = url.trim_matches([' ', '"', '\'']);
        let id = address
            .strip_prefix(page)
            .and_then(|id| id.strip_prefix('#'));
        _ = match id {
            Some(id) => write!(result, "url(#{id})"),
            None => write!(result, "url({url})"),
        };
        rest = next;
    }
    result.push_str(rest);
    Cow::Owned(result)
}

/// Finds `url(#id)`.
fn want_urls(wanted: &mut Vec<String>, value: &str) {
    for (at, _) in value.match_indices("url(") {
        let rest = value[at + 4..].trim_start_matches(['"', '\'', ' ']);
        if let Some(id) = rest.strip_prefix('#') {
            let end = id.find(['"', '\'', ')', ' ']).unwrap_or(id.len());
            wanted.push(id[..end].to_owned());
        }
    }
}

/// The matrix that transforms an element, if it is not just what its attribute `transform` says,
/// which is `attribute`. `viewport` is the size of the `<svg>` around it, and `bounds` the space
/// that the element takes up without the transform. If it gets the width of the strokes, they count
/// too.
pub(crate) fn css_transform(
    style: &ComputedValues,
    attribute: impl FnOnce() -> Option<Affine>,
    viewport: impl FnOnce() -> (f32, f32),
    bounds: impl FnOnce(Option<f32>) -> Rect<f32>,
) -> Option<[f32; 6]> {
    let style_box = style.get_box();
    let list = &style_box.transform;
    let origin = &style_box.transform_origin;
    let has_own_properties = style_box.translate != GenericTranslate::None ||
        style_box.rotate != GenericRotate::None ||
        style_box.scale != GenericScale::None;
    let mut attribute_matrix = None;
    if list.0.is_empty() {
        let is_zero = |length: &LengthPercentage| {
            length.to_length().is_some_and(|length| length.px() == 0.)
        };
        let has_origin = !is_zero(&origin.horizontal) || !is_zero(&origin.vertical);
        if !has_own_properties && !has_origin {
            return None;
        }
        attribute_matrix = attribute().filter(|matrix| *matrix != Affine::IDENTITY);
        if !has_own_properties && attribute_matrix.is_none() {
            return None;
        }
    }

    let bounds = match style_box.transform_box {
        TransformBox::ViewBox => {
            let has_percentages = origin.horizontal.to_length().is_none() ||
                origin.vertical.to_length().is_none() ||
                matches!(&style_box.translate, GenericTranslate::Translate(x, y, _)
                    if x.to_length().is_none() || y.to_length().is_none()) ||
                list.to_transform_3d_matrix(None).is_err();
            let (width, height) = if has_percentages {
                viewport()
            } else {
                Default::default()
            };
            Rect::from_size(Size2D::new(width, height))
        },
        TransformBox::ContentBox | TransformBox::FillBox => bounds(None),
        TransformBox::BorderBox | TransformBox::StrokeBox => bounds(stroke_width(style)),
    };
    let (x, y, width, height) = (
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        bounds.size.height,
    );
    let reference = euclid::Rect::new(
        euclid::Point2D::new(CSSPixelLength::new(x), CSSPixelLength::new(y)),
        euclid::Size2D::new(CSSPixelLength::new(width), CSSPixelLength::new(height)),
    );
    let (mut matrix, _) = list.to_transform_3d_matrix(Some(&reference)).ok()?;
    if let Some(attribute) = attribute_matrix {
        let [a, b, c, d, e, f] = attribute.as_coeffs().map(|number| number as f32);
        matrix = euclid::Transform3D::new_2d(a, b, c, d, e, f);
    }
    if let GenericScale::Scale(x, y, _) = &style_box.scale {
        matrix = matrix.then_scale(*x, *y, 1.);
    }
    if let GenericRotate::Rotate(angle) = &style_box.rotate {
        matrix = matrix.then_rotate(0., 0., 1., euclid::Angle::radians(angle.radians()));
    }
    if let GenericTranslate::Translate(x, y, _) = &style_box.translate {
        matrix = matrix.then_translate(euclid::Vector3D::new(
            x.resolve(CSSPixelLength::new(width)).px(),
            y.resolve(CSSPixelLength::new(height)).px(),
            0.,
        ));
    }
    let origin_x = x + origin.horizontal.resolve(CSSPixelLength::new(width)).px();
    let origin_y = y + origin.vertical.resolve(CSSPixelLength::new(height)).px();
    let matrix = matrix
        .pre_translate(euclid::Vector3D::new(-origin_x, -origin_y, 0.))
        .then_translate(euclid::Vector3D::new(origin_x, origin_y, 0.));
    Some([
        matrix.m11, matrix.m12, matrix.m21, matrix.m22, matrix.m41, matrix.m42,
    ])
}

/// How wide the strokes are that belong to the stroke box of an element. Nothing if they don't
/// count, as they are as wide as they are on the screen.
fn stroke_width(style: &ComputedValues) -> Option<f32> {
    let text = |id| style.computed_value_to_string(PropertyDeclarationId::Longhand(id));
    if text(LonghandId::VectorEffect).contains("non-scaling-stroke") {
        return None;
    }
    if matches!(style.get_inherited_svg().stroke.kind, SVGPaintKind::None) {
        return Some(0.);
    }
    let width = text(LonghandId::StrokeWidth);
    let width = width.strip_suffix("px").unwrap_or(&width).parse();
    Some(width.unwrap_or(0.))
}

/// Whether an attribute `transform` is wrong because of a comma behind the last number.
pub(crate) fn has_comma_too_many(value: &str) -> bool {
    value
        .split(')')
        .any(|before| before.trim_ascii_end().ends_with(',') && before.contains('('))
}

/// The space that a text element takes up in its own units: x, y, width, height. If `characters`
/// is given, it is about the element with only these in it.
pub(crate) fn text_bounds(
    cx: &mut JSContext,
    element: &Element,
    characters: Option<&str>,
) -> Option<(f32, f32, f32, f32)> {
    let mut writer = Writer {
        is_text_measured: true,
        is_measuring: true,
        ..Default::default()
    };
    match characters {
        Some(characters) => {
            writer.xml.push_str("<text");
            writer.text_style(element);
            writer.xml.push('>');
            escape(&mut writer.xml, characters);
            writer.xml.push_str("</text>");
        },
        None if &**element.local_name() == "text" => writer.element(element, None, 1),
        None => {
            writer.xml.push_str("<text>");
            writer.element(element, None, 1);
            writer.xml.push_str("</text>");
        },
    }
    while let Some(id) = writer.wanted.pop() {
        if writer.ids.insert(id.clone()) &&
            let Some(path) = find(cx, element, &id)
        {
            let main = std::mem::take(&mut writer.xml);
            writer.element(&path, None, 1);
            let definition = std::mem::replace(&mut writer.xml, main);
            writer
                .xml
                .insert_str(0, &format!("<defs>{definition}</defs>"));
        }
    }
    let options = element.owner_window().image_cache().inline_svg_options();
    measure(&writer.xml, &options, false)
}

/// Sanderling: exact legacy sRGB check without `AbsoluteColor::PartialEq`, which ignores
/// `IS_LEGACY_SRGB` and converts cross-space colors to Oklab.
#[inline]
fn is_legacy_srgb(c: AbsoluteColor, r: f32, g: f32, b: f32) -> bool {
    c.color_space == ColorSpace::Srgb &&
        c.flags == ColorFlags::IS_LEGACY_SRGB &&
        c.components.0 == r &&
        c.components.1 == g &&
        c.components.2 == b &&
        c.alpha == 1.0
}

#[inline]
fn text_anchor_str(anchor: TextAnchor) -> &'static str {
    match anchor {
        TextAnchor::Start => "start",
        TextAnchor::Middle => "middle",
        TextAnchor::End => "end",
    }
}

/// Sanderling: writes a resolved longhand directly into `out` without an intermediate `String`
/// allocation. Used only when `effective_zoom != 1.0` for length properties or for `filter`.
fn write_resolved_longhand(out: &mut String, name: &str, style: &ComputedValues, id: LonghandId) {
    out.push_str(name);
    out.push(':');
    let mut context = resolved::Context {
        style,
        for_property: PropertyId::NonCustom(id.into()),
        current_longhand: Some(id),
    };
    _ = style.computed_or_resolved_value(id, Some(&mut context), out);
    out.push(';');
}

fn write_style(
    out: &mut String,
    style: &ComputedValues,
    parent: Option<&ComputedValues>,
    written: WrittenAttrs,
    is_root: bool,
    is_text: bool,
) {
    // Without this, a declaration of the element itself without a semicolon would go on.
    if !out.is_empty() {
        out.push(';');
    }
    let color = style.get_inherited_text().color;
    let parent_color = parent.map(|parent| parent.get_inherited_text().color);
    let omit_root_color = is_root &&
        !written.contains(WrittenAttrs::COLOR) &&
        is_legacy_srgb(color, 0.0, 0.0, 0.0);
    if !omit_root_color && (written.contains(WrittenAttrs::COLOR) || parent_color != Some(color)) {
        out.push_str("color:");
        write_css_color(out, color);
        out.push(';');
    }

    let svg = style.get_inherited_svg();
    let parent_svg = parent.map(|parent| parent.get_inherited_svg());
    for (name, flag, paint, parent_paint, is_root_default) in [
        (
            "fill",
            WrittenAttrs::FILL,
            &svg.fill,
            parent_svg.map(|svg| &svg.fill),
            matches!(
                &svg.fill.kind,
                SVGPaintKind::Color(Color::Absolute(c)) if is_legacy_srgb(*c, 0.0, 0.0, 0.0)
            ),
        ),
        (
            "stroke",
            WrittenAttrs::STROKE,
            &svg.stroke,
            parent_svg.map(|svg| &svg.stroke),
            matches!(svg.stroke.kind, SVGPaintKind::None),
        ),
    ] {
        let has_attr = written.contains(flag);
        if is_root && !has_attr && is_root_default {
            continue;
        }
        // `currentcolor` is inherited as such.
        let uses_color = matches!(&paint.kind, SVGPaintKind::Color(color) if !color.is_absolute());
        if has_attr || parent_paint != Some(paint) || (uses_color && parent_color != Some(color)) {
            write_css_paint(out, name, paint, color);
        }
    }

    // Sanderling: compare inherited SVG fields directly against `parent_svg` and omit SVG/usvg
    // defaults on the root `<svg>` (not on `<defs>` elements where `parent == None, depth > 0`).
    let zoom = style.effective_zoom;
    let zoom_same = parent.is_none_or(|parent| parent.effective_zoom == zoom);
    let is_inherited = parent_svg.is_some_and(|parent| std::ptr::eq(parent, svg)) && zoom_same;
    if !is_inherited || written.intersects(WrittenAttrs::INHERITED_STYLE) {
        let should_write = |flag: WrittenAttrs, is_default: bool, same_as_parent: bool| {
            if written.contains(flag) {
                true
            } else if is_root {
                !is_default
            } else {
                !is_inherited && !same_as_parent
            }
        };

        if should_write(
            WrittenAttrs::FILL_OPACITY,
            matches!(svg.fill_opacity, GenericSVGOpacity::Opacity(v) if v == 1.0),
            parent_svg.is_some_and(|p| p.fill_opacity == svg.fill_opacity),
        ) {
            out.push_str("fill-opacity:");
            _ = svg.fill_opacity.to_css(&mut CssWriter::new(out));
            out.push(';');
        }

        if should_write(
            WrittenAttrs::FILL_RULE,
            svg.fill_rule == FillRule::Nonzero,
            parent_svg.is_some_and(|p| p.fill_rule == svg.fill_rule),
        ) {
            out.push_str(match svg.fill_rule {
                FillRule::Nonzero => "fill-rule:nonzero;",
                FillRule::Evenodd => "fill-rule:evenodd;",
            });
        }

        if should_write(
            WrittenAttrs::STROKE_OPACITY,
            matches!(svg.stroke_opacity, GenericSVGOpacity::Opacity(v) if v == 1.0),
            parent_svg.is_some_and(|p| p.stroke_opacity == svg.stroke_opacity),
        ) {
            out.push_str("stroke-opacity:");
            _ = svg.stroke_opacity.to_css(&mut CssWriter::new(out));
            out.push(';');
        }

        if should_write(
            WrittenAttrs::STROKE_WIDTH,
            matches!(
                &svg.stroke_width,
                GenericSVGLength::LengthPercentage(l)
                    if l.0.to_length().is_some_and(|len| zoom.unzoom(len.px()) == 1.0)
            ),
            zoom_same && parent_svg.is_some_and(|p| p.stroke_width == svg.stroke_width),
        ) {
            if zoom.is_one() {
                out.push_str("stroke-width:");
                _ = svg.stroke_width.to_css(&mut CssWriter::new(out));
                out.push(';');
            } else {
                write_resolved_longhand(out, "stroke-width", style, LonghandId::StrokeWidth);
            }
        }

        if should_write(
            WrittenAttrs::STROKE_LINECAP,
            svg.stroke_linecap == StrokeLinecap::Butt,
            parent_svg.is_some_and(|p| p.stroke_linecap == svg.stroke_linecap),
        ) {
            out.push_str(match svg.stroke_linecap {
                StrokeLinecap::Butt => "stroke-linecap:butt;",
                StrokeLinecap::Round => "stroke-linecap:round;",
                StrokeLinecap::Square => "stroke-linecap:square;",
            });
        }

        if should_write(
            WrittenAttrs::STROKE_LINEJOIN,
            svg.stroke_linejoin == StrokeLinejoin::Miter,
            parent_svg.is_some_and(|p| p.stroke_linejoin == svg.stroke_linejoin),
        ) {
            out.push_str(match svg.stroke_linejoin {
                StrokeLinejoin::Miter => "stroke-linejoin:miter;",
                StrokeLinejoin::Round => "stroke-linejoin:round;",
                StrokeLinejoin::Bevel => "stroke-linejoin:bevel;",
            });
        }

        if should_write(
            WrittenAttrs::STROKE_MITERLIMIT,
            svg.stroke_miterlimit.0 == 4.0,
            parent_svg.is_some_and(|p| p.stroke_miterlimit == svg.stroke_miterlimit),
        ) {
            out.push_str("stroke-miterlimit:");
            _ = svg.stroke_miterlimit.to_css(&mut CssWriter::new(out));
            out.push(';');
        }

        if should_write(
            WrittenAttrs::STROKE_DASHARRAY,
            matches!(&svg.stroke_dasharray, GenericSVGStrokeDashArray::Values(v) if v.is_empty()),
            zoom_same && parent_svg.is_some_and(|p| p.stroke_dasharray == svg.stroke_dasharray),
        ) {
            if zoom.is_one() {
                out.push_str("stroke-dasharray:");
                _ = svg.stroke_dasharray.to_css(&mut CssWriter::new(out));
                out.push(';');
            } else {
                write_resolved_longhand(
                    out,
                    "stroke-dasharray",
                    style,
                    LonghandId::StrokeDasharray,
                );
            }
        }

        if should_write(
            WrittenAttrs::STROKE_DASHOFFSET,
            matches!(
                &svg.stroke_dashoffset,
                GenericSVGLength::LengthPercentage(l)
                    if l.to_length().is_some_and(|len| len.px() == 0.0)
            ),
            zoom_same && parent_svg.is_some_and(|p| p.stroke_dashoffset == svg.stroke_dashoffset),
        ) {
            if zoom.is_one() {
                out.push_str("stroke-dashoffset:");
                _ = svg.stroke_dashoffset.to_css(&mut CssWriter::new(out));
                out.push(';');
            } else {
                write_resolved_longhand(
                    out,
                    "stroke-dashoffset",
                    style,
                    LonghandId::StrokeDashoffset,
                );
            }
        }
    }

    if is_text {
        write_font(out, style);
    }

    // The layout of the page applies the outer element's own ones.
    if is_root {
        return;
    }
    let visibility = style.get_inherited_box().visibility;
    if written.contains(WrittenAttrs::VISIBILITY) ||
        parent.is_some_and(|parent| parent.get_inherited_box().visibility != visibility)
    {
        out.push_str(match visibility {
            Visibility::Visible => "visibility:visible;",
            Visibility::Hidden => "visibility:hidden;",
            Visibility::Collapse => "visibility:collapse;",
        });
    }
    let effects = style.get_effects();
    let opacity = effects.opacity;
    if opacity != 1. || written.contains(WrittenAttrs::OPACITY) {
        _ = write!(out, "opacity:{opacity};");
    }
    if effects.mix_blend_mode != MixBlendMode::Normal {
        out.push_str("mix-blend-mode:");
        _ = effects.mix_blend_mode.to_css(&mut CssWriter::new(out));
        out.push(';');
    }
    if !effects.filter.0.is_empty() {
        write_resolved_longhand(out, "filter", style, LonghandId::Filter);
    }

    let own_svg = style.get_svg();
    if let ClipPath::Url(url) = &own_svg.clip_path &&
        let Some(id) = url_fragment(url)
    {
        out.push_str("clip-path:url(#");
        out.push_str(&id);
        out.push_str(");");
    }

    // Sanderling: direct Stylo checks for the 12 non-attribute-hint SVG properties, avoiding
    // 12 `computed_value_to_string` heap allocations per SVG element.
    let stop_color = own_svg.stop_color.resolve_to_absolute(&color);
    if !is_legacy_srgb(stop_color, 0.0, 0.0, 0.0) {
        out.push_str("stop-color:");
        write_css_color(out, stop_color);
        out.push(';');
    }
    if own_svg.stop_opacity != 1.0 {
        out.push_str("stop-opacity:");
        _ = own_svg.stop_opacity.to_css(&mut CssWriter::new(out));
        out.push(';');
    }
    let flood_color = own_svg.flood_color.resolve_to_absolute(&color);
    if !is_legacy_srgb(flood_color, 0.0, 0.0, 0.0) {
        out.push_str("flood-color:");
        write_css_color(out, flood_color);
        out.push(';');
    }
    if own_svg.flood_opacity != 1.0 {
        out.push_str("flood-opacity:");
        _ = own_svg.flood_opacity.to_css(&mut CssWriter::new(out));
        out.push(';');
    }
    let lighting_color = own_svg.lighting_color.resolve_to_absolute(&color);
    if !is_legacy_srgb(lighting_color, 1.0, 1.0, 1.0) {
        out.push_str("lighting-color:");
        write_css_color(out, lighting_color);
        out.push(';');
    }
    if svg.clip_rule != FillRule::Nonzero {
        out.push_str("clip-rule:evenodd;");
    }
    if svg.text_anchor != TextAnchor::Start {
        out.push_str("text-anchor:");
        out.push_str(text_anchor_str(svg.text_anchor));
        out.push(';');
    }
    if svg.paint_order.0 != 0 {
        out.push_str("paint-order:");
        _ = svg.paint_order.to_css(&mut CssWriter::new(out));
        out.push(';');
    }
    for (name, marker) in [
        ("marker-start", &svg.marker_start),
        ("marker-mid", &svg.marker_mid),
        ("marker-end", &svg.marker_end),
    ] {
        if let UrlOrNone::Url(url) = marker {
            if let Some(id) = url_fragment(url) {
                out.push_str(name);
                out.push_str(":url(#");
                out.push_str(&id);
                out.push_str(");");
            } else {
                out.push_str(name);
                out.push(':');
                _ = url.to_css(&mut CssWriter::new(out));
                out.push(';');
            }
        }
    }
    if own_svg.vector_effect != VectorEffect::NONE {
        out.push_str("vector-effect:");
        _ = own_svg.vector_effect.to_css(&mut CssWriter::new(out));
        out.push(';');
    }

    if style.get_box().display.is_none() {
        out.push_str("display:none;");
    } else if written.contains(WrittenAttrs::DISPLAY) {
        out.push_str("display:inline;");
    }
}

/// Loads the fonts of `@font-face` rules that this text needs, if that has not happened yet. The
/// drawing library only sees those that are there.
fn load_fonts(element: &Element, style: &ComputedValues, text: &str) {
    let window = element.owner_window();
    let font_context = window.font_context();
    let font_group = font_context.font_group(style.clone_font());
    let mut last = None;
    for character in text.chars().filter(|character| !character.is_whitespace()) {
        if last.replace(character) != Some(character) {
            font_group.find_by_codepoint(&font_context, character, None, Language::UNKNOWN);
        }
    }
}

fn write_font(out: &mut String, style: &ComputedValues) {
    let font = style.get_font();
    out.push_str("font-family:");
    _ = font.font_family.to_css(&mut CssWriter::new(out));
    out.push_str(";font-size:");
    let font_size =
        CSSPixelLength::new(style.effective_zoom.unzoom(font.font_size.computed_size().px()));
    _ = font_size.to_css(&mut CssWriter::new(out));
    out.push_str(";font-style:");
    _ = font.font_style.to_css(&mut CssWriter::new(out));
    out.push_str(";font-weight:");
    _ = font.font_weight.to_css(&mut CssWriter::new(out));
    out.push(';');

    if let Some(len) = style.get_inherited_text().letter_spacing.0.to_length() {
        let px = style.effective_zoom.unzoom(len.px());
        if px != 0. {
            out.push_str("letter-spacing:");
            _ = CSSPixelLength::new(px).to_css(&mut CssWriter::new(out));
            out.push(';');
        }
    }
}

fn write_text_style(out: &mut String, style: Option<&ComputedValues>) {
    if let Some(style) = style {
        write_font(out, style);
        out.push_str("text-anchor:");
        out.push_str(text_anchor_str(style.get_inherited_svg().text_anchor));
        out.push(';');
    }
}

/// The id after the `#` in a computed `url()`, as it is in the attribute `id`. In the URL, most
/// characters that are not ASCII are percent-encoded; ids made by React have some.
pub(super) fn id_in_url(url: &str) -> Option<String> {
    let (_, id) = url.trim_end_matches(['"', '\'', ')']).rsplit_once('#')?;
    Some(percent_decode_str(id).decode_utf8_lossy().into_owned())
}

/// Sanderling: extracts the `#fragment` directly from a `ComputedUrl` without serializing
/// `url(...)` into an intermediate `String`. In the URL, most non-ASCII characters are
/// percent-encoded; ids made by React have some.
fn url_fragment(url: &ComputedUrl) -> Option<Cow<'_, str>> {
    let raw = match url {
        ComputedUrl::Valid(u) => u.as_str(),
        ComputedUrl::Invalid(s) => s.as_str(),
    };
    let (_, id) = raw.rsplit_once('#')?;
    Some(percent_decode_str(id).decode_utf8_lossy())
}

#[inline]
fn lp_px(lp: &LengthPercentage, style: &ComputedValues) -> Option<f32> {
    lp.to_length()
        .map(|len| style.effective_zoom.unzoom(len.px()))
}

fn write_geometry_attr(
    out: &mut String,
    element: &Element,
    name: &str,
    local: &LocalName,
    flag: WrittenAttrs,
    pixels: Option<f32>,
    written: &mut WrittenAttrs,
) {
    let Some(pixels) = pixels else {
        return;
    };
    let is_same = match element.get_attribute_string_ref(local) {
        Some(attribute) => (&**attribute.value())
            .trim()
            .trim_end_matches("px")
            .parse::<f32>()
            .is_ok_and(|number| (number - pixels).abs() < 0.02),
        None => pixels == 0.,
    };
    if !is_same {
        _ = write!(out, " {name}=\"{pixels}\"");
        written.insert(flag);
    }
}

/// The place and size that stylesheets give a shape, if its attributes say something else.
fn write_geometry(
    out: &mut String,
    element: &Element,
    style: &ComputedValues,
    written: &mut WrittenAttrs,
) {
    let svg = style.get_svg();
    match &**element.local_name() {
        "circle" => {
            write_geometry_attr(
                out,
                element,
                "cx",
                &local_name!("cx"),
                WrittenAttrs::CX,
                lp_px(&svg.cx, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "cy",
                &local_name!("cy"),
                WrittenAttrs::CY,
                lp_px(&svg.cy, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "r",
                &local_name!("r"),
                WrittenAttrs::R,
                lp_px(&svg.r.0, style),
                written,
            );
        },
        "ellipse" => {
            let rx = match &svg.rx {
                GenericLengthPercentageOrAuto::LengthPercentage(l) => lp_px(&l.0, style),
                GenericLengthPercentageOrAuto::Auto => None,
            };
            let ry = match &svg.ry {
                GenericLengthPercentageOrAuto::LengthPercentage(l) => lp_px(&l.0, style),
                GenericLengthPercentageOrAuto::Auto => None,
            };
            write_geometry_attr(
                out,
                element,
                "cx",
                &local_name!("cx"),
                WrittenAttrs::CX,
                lp_px(&svg.cx, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "cy",
                &local_name!("cy"),
                WrittenAttrs::CY,
                lp_px(&svg.cy, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "rx",
                &local_name!("rx"),
                WrittenAttrs::RX,
                rx,
                written,
            );
            write_geometry_attr(
                out,
                element,
                "ry",
                &local_name!("ry"),
                WrittenAttrs::RY,
                ry,
                written,
            );
        },
        "rect" => {
            let pos = style.get_position();
            let rx = match &svg.rx {
                GenericLengthPercentageOrAuto::LengthPercentage(l) => lp_px(&l.0, style),
                GenericLengthPercentageOrAuto::Auto => None,
            };
            let ry = match &svg.ry {
                GenericLengthPercentageOrAuto::LengthPercentage(l) => lp_px(&l.0, style),
                GenericLengthPercentageOrAuto::Auto => None,
            };
            let width = match &pos.width {
                GenericSize::LengthPercentage(l) => lp_px(&l.0, style),
                _ => None,
            };
            let height = match &pos.height {
                GenericSize::LengthPercentage(l) => lp_px(&l.0, style),
                _ => None,
            };
            write_geometry_attr(
                out,
                element,
                "rx",
                &local_name!("rx"),
                WrittenAttrs::RX,
                rx,
                written,
            );
            write_geometry_attr(
                out,
                element,
                "ry",
                &local_name!("ry"),
                WrittenAttrs::RY,
                ry,
                written,
            );
            write_geometry_attr(
                out,
                element,
                "x",
                &local_name!("x"),
                WrittenAttrs::X,
                lp_px(&svg.x, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "y",
                &local_name!("y"),
                WrittenAttrs::Y,
                lp_px(&svg.y, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "width",
                &local_name!("width"),
                WrittenAttrs::WIDTH,
                width,
                written,
            );
            write_geometry_attr(
                out,
                element,
                "height",
                &local_name!("height"),
                WrittenAttrs::HEIGHT,
                height,
                written,
            );
        },
        "image" => {
            let pos = style.get_position();
            let width = match &pos.width {
                GenericSize::LengthPercentage(l) => lp_px(&l.0, style),
                _ => None,
            };
            let height = match &pos.height {
                GenericSize::LengthPercentage(l) => lp_px(&l.0, style),
                _ => None,
            };
            write_geometry_attr(
                out,
                element,
                "x",
                &local_name!("x"),
                WrittenAttrs::X,
                lp_px(&svg.x, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "y",
                &local_name!("y"),
                WrittenAttrs::Y,
                lp_px(&svg.y, style),
                written,
            );
            write_geometry_attr(
                out,
                element,
                "width",
                &local_name!("width"),
                WrittenAttrs::WIDTH,
                width,
                written,
            );
            write_geometry_attr(
                out,
                element,
                "height",
                &local_name!("height"),
                WrittenAttrs::HEIGHT,
                height,
                written,
            );
        },
        _ => {},
    }
}

fn write_css_paint(out: &mut String, name: &str, paint: &SVGPaint, current_color: AbsoluteColor) {
    match &paint.kind {
        SVGPaintKind::None => {
            out.push_str(name);
            out.push_str(":none;");
        },
        SVGPaintKind::Color(color) => {
            out.push_str(name);
            out.push(':');
            write_css_color(out, color.resolve_to_absolute(&current_color));
            out.push(';');
        },
        // Computed URLs have the address of the page in them.
        SVGPaintKind::PaintServer(url) => {
            if let Some(id) = url_fragment(url) {
                out.push_str(name);
                out.push_str(":url(#");
                out.push_str(&id);
                out.push_str(");");
            }
        },
        SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke => {},
    }
}

/// In a notation that every SVG library knows.
#[inline]
fn write_css_color(out: &mut String, color: AbsoluteColor) {
    _ = color.into_srgb_legacy().to_css(&mut CssWriter::new(out));
}

thread_local! {
    /// The bounds of elements, by a hash of what they look like.
    static BOUNDS: RefCell<FxHashMap<u64, (f32, f32, f32, f32)>> = Default::default();
}

const MAX_BOUNDS: usize = 1000;

fn measure(
    element: &str,
    options: &usvg::Options,
    with_strokes: bool,
) -> Option<(f32, f32, f32, f32)> {
    let xml = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 1 1\">{element}</svg>"
    );
    let bounds = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let tree = usvg::Tree::from_str(&xml, options).ok()?;
        if with_strokes {
            tree.root().abs_stroke_bounding_box()
        } else {
            tree.root().abs_bounding_box()
        }
    }));
    bounds
        .ok()
        .flatten()
        .map(|bounds| (bounds.x(), bounds.y(), bounds.width(), bounds.height()))
}

/// Whether a name can be used in XML. HTML allows almost everything.
pub(super) fn is_plain_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_') &&
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Sanderling: slice-based XML escaping to avoid per-char UTF-8 decoding and `String::push`.
pub(super) fn escape(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let replacement = match bytes[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            // XML does not allow control characters other than \t (0x09), \n (0x0A), \r (0x0D).
            0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F => "",
            // XML does not allow U+FFFE ([0xEF, 0xBF, 0xBE]) or U+FFFF ([0xEF, 0xBF, 0xBF]).
            0xEF if i + 2 < bytes.len() &&
                bytes[i + 1] == 0xBF &&
                matches!(bytes[i + 2], 0xBE | 0xBF) =>
            {
                if start < i {
                    out.push_str(&text[start..i]);
                }
                i += 3;
                start = i;
                continue;
            },
            _ => {
                i += 1;
                continue;
            },
        };
        if start < i {
            out.push_str(&text[start..i]);
        }
        out.push_str(replacement);
        i += 1;
        start = i;
    }
    if start < bytes.len() {
        out.push_str(&text[start..]);
    }
}
