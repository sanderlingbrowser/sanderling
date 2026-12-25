/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: writes an inline `<svg>` as a document of its own, for the library that draws SVG.
//!
//! That library knows nothing of the page's stylesheets, so the computed style of each element is
//! written into it. Elements of the page that the drawing refers to are written too. The size of
//! the outer element is left out, as it is drawn for the box that layout gives it.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::panic::AssertUnwindSafe;

use euclid::default::{Point2D, Rect, Size2D};
use html5ever::{LocalName, ns};
use js::context::JSContext;
use percent_encoding::percent_decode_str;
use resvg::usvg;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use style::color::AbsoluteColor;
use style::computed_values::mix_blend_mode::T as MixBlendMode;
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId};
use style::values::computed::{CSSPixelLength, SVGPaint, TransformBox};
use style::values::generics::basic_shape::ClipPath;
use style::values::generics::svg::SVGPaintKind;
use style::values::generics::transform::{GenericRotate, GenericScale, GenericTranslate};
use style_traits::ToCss;

use crate::dom::bindings::codegen::Bindings::DocumentFragmentBinding::DocumentFragmentMethods;
use crate::dom::bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::Element;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::text::Text;

/// Elements below this are left out, so that a page cannot use up the stack.
const MAX_DEPTH: usize = 200;

/// Properties that descendants inherit, with values that mean the same in an attribute.
const INHERITED: [(&str, LonghandId); 9] = [
    ("fill-opacity", LonghandId::FillOpacity),
    ("fill-rule", LonghandId::FillRule),
    ("stroke-opacity", LonghandId::StrokeOpacity),
    ("stroke-width", LonghandId::StrokeWidth),
    ("stroke-linecap", LonghandId::StrokeLinecap),
    ("stroke-linejoin", LonghandId::StrokeLinejoin),
    ("stroke-miterlimit", LonghandId::StrokeMiterlimit),
    ("stroke-dasharray", LonghandId::StrokeDasharray),
    ("stroke-dashoffset", LonghandId::StrokeDashoffset),
];

/// Properties of the element alone that have no attribute hints. They are only written if a
/// stylesheet sets them to something else than the initial value.
const OWN: [(&str, LonghandId, &str); 12] = [
    ("stop-color", LonghandId::StopColor, "rgb(0, 0, 0)"),
    ("stop-opacity", LonghandId::StopOpacity, "1"),
    ("flood-color", LonghandId::FloodColor, "rgb(0, 0, 0)"),
    ("flood-opacity", LonghandId::FloodOpacity, "1"),
    ("lighting-color", LonghandId::LightingColor, "rgb(255, 255, 255)"),
    ("clip-rule", LonghandId::ClipRule, "nonzero"),
    ("text-anchor", LonghandId::TextAnchor, "start"),
    ("paint-order", LonghandId::PaintOrder, "normal"),
    ("marker-start", LonghandId::MarkerStart, "none"),
    ("marker-mid", LonghandId::MarkerMid, "none"),
    ("marker-end", LonghandId::MarkerEnd, "none"),
    ("vector-effect", LonghandId::VectorEffect, "none"),
];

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

/// The place and size of shapes. Stylesheets can set these too.
const GEOMETRY: [(&str, LonghandId); 9] = [
    ("cx", LonghandId::Cx),
    ("cy", LonghandId::Cy),
    ("r", LonghandId::R),
    ("rx", LonghandId::Rx),
    ("ry", LonghandId::Ry),
    ("x", LonghandId::X),
    ("y", LonghandId::Y),
    ("width", LonghandId::Width),
    ("height", LonghandId::Height),
];

const FONT: [(&str, LonghandId); 4] = [
    ("font-family", LonghandId::FontFamily),
    ("font-size", LonghandId::FontSize),
    ("font-style", LonghandId::FontStyle),
    ("font-weight", LonghandId::FontWeight),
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
        page: page.into(),
        ..Default::default()
    };
    writer.root = DomRoot::downcast(DomRoot::from_ref(svg));
    writer.element(svg, None, 0);

    // What the drawing refers to in other places of the page, and what that refers to.
    let mut others = String::new();
    while let Some(id) = writer.wanted.pop() {
        if writer.ids.contains(&id) {
            continue;
        }
        if let Some(element) = find(cx, svg, &id) {
            let main = std::mem::take(&mut writer.xml);
            writer.element(&element, None, 1);
            others.push_str(&std::mem::replace(&mut writer.xml, main));
        }
        // Also if there is none, or it has another id by now, to not look for it again.
        writer.ids.insert(id);
    }
    for (_, element) in &writer.sprite_elements {
        others.push_str(element);
    }
    if !others.is_empty() {
        let end = writer.xml.rfind("</svg>").unwrap_or(writer.xml.len());
        writer.xml.insert_str(end, &format!("<defs>{others}</defs>"));
    }
    writer.xml
}

fn find(cx: &mut JSContext, svg: &Element, id: &str) -> Option<DomRoot<Element>> {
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
    /// The ids of the elements that are written.
    ids: FxHashSet<String>,
    /// The ids that are referred to.
    wanted: Vec<String>,
    /// The size of the innermost `<svg>` in its own units.
    viewport: (f32, f32),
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
    fn element(&mut self, element: &Element, parent: Option<&ComputedValues>, depth: usize) {
        let name = element.local_name();
        if !element.is_svg_element() ||
            depth > MAX_DEPTH ||
            !is_plain_name(name) ||
            &**name == "script" ||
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
        let mut style_attribute = String::new();
        let mut written = FxHashSet::default();
        // The box that percentages of the transforms refer to.
        let viewport = std::mem::take(&mut self.viewport);
        self.viewport = match element.downcast::<SVGSVGElement>() {
            Some(svg) => svg.view_box_size().unwrap_or(viewport),
            None => viewport,
        };
        let is_measured = std::mem::take(&mut self.is_measuring);
        let has_transform = is_measured ||
            !is_root &&
            style
                .as_ref()
                .is_some_and(|style| self.write_transform(element, style, depth));
        if let Some(style) = &style {
            write_geometry(&mut self.xml, element, style, &mut written);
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
            let value = &*self.local_urls(value);
            // The layout of the page takes care of the outer element's own style and size.
            if is_root && matches!(name, "width" | "height" | "preserveAspectRatio" | "x" | "y") {
                continue;
            }
            if has_transform && matches!(name, "transform" | "transform-origin") {
                continue;
            }
            if name == "style" {
                if !is_root {
                    for declaration in value.split(';') {
                        let name = declaration.split(':').next().unwrap_or_default().trim();
                        if FROM_STYLE_ATTRIBUTE.contains(&name) && !declaration.contains("var(") {
                            style_attribute.push_str(declaration);
                            style_attribute.push(';');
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
                name.starts_with("aria-") || !written.insert(name.to_owned()) {
                continue;
            }
            match name {
                "id" => {
                    self.ids.insert(value.to_owned());
                },
                "href" | "xlink:href" => {
                    let value = value.trim();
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
                _ => self.want_urls(value),
            }
            self.xml.push(' ');
            self.xml.push_str(name);
            self.xml.push_str("=\"");
            escape(&mut self.xml, value);
            self.xml.push('"');
        }
        if style_attribute.contains("url(") {
            style_attribute = self.local_urls(&style_attribute).into_owned();
        }
        self.want_urls(&style_attribute);

        if self.is_text_measured {
            style_attribute.clear();
            write_text_style(&mut style_attribute, style.as_deref());
        } else if let Some(style) = &style {
            let has = |name: &str| written.contains(name);
            let is_text = matches!(&**name, "text" | "tspan" | "textPath");
            write_style(
                &mut style_attribute,
                style,
                parent,
                &has,
                is_root,
                is_text,
            );
            self.want_urls(&style_attribute);
        }
        if !style_attribute.is_empty() {
            self.xml.push_str(" style=\"");
            escape(&mut self.xml, &style_attribute);
            self.xml.push('"');
        }
        self.xml.push('>');

        for child in element.upcast::<Node>().children() {
            if let Some(child) = child.downcast::<Element>() {
                self.element(child, style.as_deref().or(parent), depth + 1);
            } else if child.is::<Text>() {
                let text = child.downcast::<CharacterData>().unwrap();
                escape(&mut self.xml, &text.data());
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
    fn write_transform(&mut self, element: &Element, style: &ComputedValues, depth: usize) -> bool {
        let bounds = || {
            let (x, y, width, height) = self.bounds(element, depth);
            Rect::new(Point2D::new(x, y), Size2D::new(width, height))
        };
        let Some([a, b, c, d, e, f]) = css_transform(style, self.viewport, bounds) else {
            return false;
        };
        _ = write!(self.xml, " transform=\"matrix({a} {b} {c} {d} {e} {f})\"");
        true
    }

    /// The space that an element takes up without its own transform: x, y, width, height.
    fn bounds(&self, element: &Element, depth: usize) -> (f32, f32, f32, f32) {
        let number = |name: &str| {
            element
                .get_attribute_string_value(&LocalName::from(name))
                .and_then(|value| value.trim().parse::<f32>().ok())
        };
        let round = |rx: Option<f32>, ry: Option<f32>| {
            let (x, y) = (number("cx").unwrap_or(0.), number("cy").unwrap_or(0.));
            rx.zip(ry)
                .map(|(rx, ry)| (x - rx, y - ry, 2. * rx, 2. * ry))
        };
        let simple = match &**element.local_name() {
            "circle" => round(number("r"), number("r")),
            "ellipse" => round(number("rx"), number("ry")),
            "rect" => number("width").zip(number("height")).map(|(width, height)| {
                let (x, y) = (number("x").unwrap_or(0.), number("y").unwrap_or(0.));
                (x, y, width, height)
            }),
            _ => None,
        };
        if let Some(bounds) = simple {
            return bounds;
        }

        // The drawing library knows about the others.
        let mut writer = Writer {
            is_measuring: true,
            viewport: self.viewport,
            ..Default::default()
        };
        writer.element(element, None, depth.max(1));
        let hash = {
            let mut hasher = FxHasher::default();
            writer.xml.hash(&mut hasher);
            hasher.finish()
        };
        BOUNDS.with_borrow_mut(|known| {
            if known.len() > MAX_BOUNDS {
                known.clear();
            }
            *known.entry(hash).or_insert_with(|| {
                measure(&writer.xml, &usvg::Options::default()).unwrap_or_default()
            })
        })
    }

    fn text_style(&mut self, element: &Element) {
        let style = element.style_without_reflow();
        let mut attribute = String::new();
        write_text_style(&mut attribute, style.as_deref());
        self.xml.push_str(" style=\"");
        escape(&mut self.xml, &attribute);
        self.xml.push('"');
    }

    /// Makes `url(#id)` of `url(address-of-the-page#id)`, which scripts write for pages with a
    /// `<base>`. The library that draws the SVG only knows the first.
    fn local_urls<'a>(&self, value: &'a str) -> Cow<'a, str> {
        if self.page.is_empty() || !value.contains("url(") || !value.contains(&self.page) {
            return Cow::Borrowed(value);
        }
        let mut result = String::with_capacity(value.len());
        let mut rest = value;
        while let Some((before, after)) = rest.split_once("url(") {
            result.push_str(before);
            let (url, next) = after.split_once(')').unwrap_or((after, ""));
            let address = url.trim_matches([' ', '"', '\'']);
            let id = address
                .strip_prefix(&*self.page)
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
    fn want_urls(&mut self, value: &str) {
        for (at, _) in value.match_indices("url(") {
            let rest = value[at + 4..].trim_start_matches(['"', '\'', ' ']);
            if let Some(id) = rest.strip_prefix('#') {
                let end = id.find(['"', '\'', ')', ' ']).unwrap_or(id.len());
                self.wanted.push(id[..end].to_owned());
            }
        }
    }
}

/// The matrix of the transform that stylesheets give to an element, if there is one. `viewport` is
/// the size of the `<svg>` around it, and `bounds` the space that the element takes up without it.
pub(crate) fn css_transform(
    style: &ComputedValues,
    viewport: (f32, f32),
    bounds: impl FnOnce() -> Rect<f32>,
) -> Option<[f32; 6]> {
    let style_box = style.get_box();
    let list = &style_box.transform;
    if list.0.is_empty() &&
        style_box.translate == GenericTranslate::None &&
        style_box.rotate == GenericRotate::None &&
        style_box.scale == GenericScale::None
    {
        return None;
    }
    let bounds = match style_box.transform_box {
        TransformBox::ViewBox => Rect::from_size(Size2D::new(viewport.0, viewport.1)),
        _ => bounds(),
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
    let origin = &style_box.transform_origin;
    let origin_x = x + origin.horizontal.resolve(CSSPixelLength::new(width)).px();
    let origin_y = y + origin.vertical.resolve(CSSPixelLength::new(height)).px();
    let matrix = matrix
        .pre_translate(euclid::Vector3D::new(-origin_x, -origin_y, 0.))
        .then_translate(euclid::Vector3D::new(origin_x, origin_y, 0.));
    Some([
        matrix.m11, matrix.m12, matrix.m21, matrix.m22, matrix.m41, matrix.m42,
    ])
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
            writer.xml.insert_str(0, &format!("<defs>{definition}</defs>"));
        }
    }
    let options = element.owner_window().image_cache().inline_svg_options();
    measure(&writer.xml, &options)
}

fn write_style(
    out: &mut String,
    style: &ComputedValues,
    parent: Option<&ComputedValues>,
    has_attribute: &dyn Fn(&str) -> bool,
    is_root: bool,
    is_text: bool,
) {
    // Without this, a declaration of the element itself without a semicolon would go on.
    if !out.is_empty() {
        out.push(';');
    }
    let color = style.get_inherited_text().color;
    let parent_color = parent.map(|parent| parent.get_inherited_text().color);
    if parent_color != Some(color) {
        _ = write!(out, "color:{};", css_color(color));
    }

    let svg = style.get_inherited_svg();
    let parent_svg = parent.map(|parent| parent.get_inherited_svg());
    for (name, paint, parent_paint) in [
        ("fill", &svg.fill, parent_svg.map(|svg| &svg.fill)),
        ("stroke", &svg.stroke, parent_svg.map(|svg| &svg.stroke)),
    ] {
        // `currentcolor` is inherited as such.
        let uses_color = matches!(&paint.kind, SVGPaintKind::Color(color) if !color.is_absolute());
        if has_attribute(name) ||
            parent_paint != Some(paint) ||
            (uses_color && parent_color != Some(color))
        {
            if let Some(paint) = css_paint(paint, color) {
                _ = write!(out, "{name}:{paint};");
            }
        }
    }

    let is_inherited = parent_svg.is_some_and(|parent| std::ptr::eq(parent, svg));
    for (name, longhand) in INHERITED {
        let has_attribute = has_attribute(name);
        if is_inherited && !has_attribute {
            continue;
        }
        let id = PropertyDeclarationId::Longhand(longhand);
        let value = style.computed_value_to_string(id);
        if has_attribute || parent.is_none_or(|parent| parent.computed_value_to_string(id) != value)
        {
            _ = write!(out, "{name}:{value};");
        }
    }

    if is_text {
        write_font(out, style);
    }

    // The layout of the page applies the outer element's own ones.
    if is_root {
        return;
    }
    let visibility = PropertyDeclarationId::Longhand(LonghandId::Visibility);
    let value = style.computed_value_to_string(visibility);
    if has_attribute("visibility") ||
        parent.is_some_and(|parent| parent.computed_value_to_string(visibility) != value)
    {
        _ = write!(out, "visibility:{value};");
    }
    let opacity = style.get_effects().opacity;
    if opacity != 1. || has_attribute("opacity") {
        _ = write!(out, "opacity:{opacity};");
    }
    if style.get_effects().mix_blend_mode != MixBlendMode::Normal {
        let id = PropertyDeclarationId::Longhand(LonghandId::MixBlendMode);
        _ = write!(out, "mix-blend-mode:{};", style.computed_value_to_string(id));
    }
    if !style.get_effects().filter.0.is_empty() {
        let id = PropertyDeclarationId::Longhand(LonghandId::Filter);
        _ = write!(out, "filter:{};", style.computed_value_to_string(id));
    }
    if let ClipPath::Url(url) = &style.get_svg().clip_path &&
        let Some(id) = id_in_url(&url.to_css_string())
    {
        _ = write!(out, "clip-path:url(#{id});");
    }
    for (name, longhand, initial) in OWN {
        let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
        if value != initial && value != "auto" {
            write_own(out, name, &value);
        }
    }
    if style.get_box().display.is_none() {
        out.push_str("display:none;");
    } else if has_attribute("display") {
        out.push_str("display:inline;");
    }
}

fn write_font(out: &mut String, style: &ComputedValues) {
    for (name, longhand) in FONT {
        let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
        _ = write!(out, "{name}:{value};");
    }
    let id = PropertyDeclarationId::Longhand(LonghandId::LetterSpacing);
    let value = style.computed_value_to_string(id);
    if value.ends_with("px") {
        _ = write!(out, "letter-spacing:{value};");
    }
}

fn write_text_style(out: &mut String, style: Option<&ComputedValues>) {
    if let Some(style) = style {
        write_font(out, style);
        let anchor = PropertyDeclarationId::Longhand(LonghandId::TextAnchor);
        _ = write!(out, "text-anchor:{};", style.computed_value_to_string(anchor));
    }
}

/// The id after the `#` in a computed `url()`, as it is in the attribute `id`. In the URL, most
/// characters that are not ASCII are percent-encoded; ids made by React have some.
fn id_in_url(url: &str) -> Option<String> {
    let (_, id) = url.trim_end_matches(['"', '\'', ')']).rsplit_once('#')?;
    Some(percent_decode_str(id).decode_utf8_lossy().into_owned())
}

/// Writes a property as other SVG software understands it.
fn write_own(out: &mut String, name: &str, value: &str) {
    // Computed URLs have the address of the page in them.
    let id = value.strip_prefix("url(").and_then(id_in_url);
    _ = match id {
        Some(id) => write!(out, "{name}:url(#{id});"),
        None => write!(out, "{name}:{value};"),
    };
}

/// The place and size that stylesheets give a shape, if its attributes say something else.
fn write_geometry(
    out: &mut String,
    element: &Element,
    style: &ComputedValues,
    written: &mut FxHashSet<String>,
) {
    let names: &[&str] = match &**element.local_name() {
        "circle" => &["cx", "cy", "r"],
        "ellipse" => &["cx", "cy", "rx", "ry"],
        "rect" => &["x", "y", "width", "height", "rx", "ry"],
        _ => return,
    };
    for (name, longhand) in GEOMETRY {
        if !names.contains(&name) {
            continue;
        }
        let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
        let Some(pixels) = value
            .strip_suffix("px")
            .and_then(|value| value.parse::<f32>().ok())
        else {
            continue;
        };
        let attribute = element.get_attribute_string_value(&LocalName::from(name));
        let is_same = match &attribute {
            Some(attribute) => attribute
                .trim()
                .trim_end_matches("px")
                .parse::<f32>()
                .is_ok_and(|number| (number - pixels).abs() < 0.02),
            None => pixels == 0.,
        };
        if !is_same {
            _ = write!(out, " {name}=\"{pixels}\"");
            written.insert(name.to_owned());
        }
    }
}

fn css_paint(paint: &SVGPaint, current_color: AbsoluteColor) -> Option<String> {
    Some(match &paint.kind {
        SVGPaintKind::None => "none".to_owned(),
        SVGPaintKind::Color(color) => css_color(color.resolve_to_absolute(&current_color)),
        // Computed URLs have the address of the page in them.
        SVGPaintKind::PaintServer(url) => {
            let id = id_in_url(&url.to_css_string())?;
            format!("url(#{id})")
        },
        SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke => return None,
    })
}

/// In a notation that every SVG library knows.
fn css_color(color: AbsoluteColor) -> String {
    color.into_srgb_legacy().to_css_string()
}

thread_local! {
    /// The bounds of elements, by a hash of what they look like.
    static BOUNDS: RefCell<FxHashMap<u64, (f32, f32, f32, f32)>> = Default::default();
}

const MAX_BOUNDS: usize = 1000;

fn measure(element: &str, options: &usvg::Options) -> Option<(f32, f32, f32, f32)> {
    let xml = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 1 1\">{element}</svg>"
    );
    let bounds = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let tree = usvg::Tree::from_str(&xml, options).ok()?;
        tree.root().abs_bounding_box()
    }));
    bounds.ok().flatten().map(|bounds| {
        (bounds.x(), bounds.y(), bounds.width(), bounds.height())
    })
}

/// Whether a name can be used in XML. HTML allows almost everything.
pub(super) fn is_plain_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_') &&
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn escape(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(character),
            // XML does not allow these.
            '\0'..' ' | '\u{fffe}' | '\u{ffff}' => {},
            _ => out.push(character),
        }
    }
}
